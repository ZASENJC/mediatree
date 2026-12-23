//! TMDB 单来源解析：IMDB ID → TMDB ID → 标题搜索。跨来源回退归 metadata。

use crate::api::Api;
use crate::detail::{fetch, fetch_by_imdb, search, Kind};
use crate::media_type;
use mt_naming::py::strip;
use mt_naming::{
    build_search_queries, candidate_title_matches, clean_search_title, extract_imdb_id,
    first_tmdb_token, is_specific_search_query, TmdbIdToken,
};
use plugin_support::json::{parse, Json};
use plugin_support::types::{Host, Level, ResolveInput, ResolveMode};

/// 只评估每次搜索的前几条，与 Python 相同。
const EVALUATED: usize = 3;
const MAX_ALIASES: usize = 5;
const MAX_ALIAS_QUERIES: usize = 3;

pub struct Match {
    pub detail: Json,
    pub exact: bool,
}

/// `kind` 为 `None` 时是 `auto`：同时考虑电影与剧集。
pub fn resolve<H: Host>(
    api: &mut Api<'_, H>,
    kind: Option<Kind>,
    input: &ResolveInput,
) -> Option<Match> {
    if !api.has_auth() {
        api.host
            .log(Level::Warn, "TMDB credentials not configured, skipping");
        return None;
    }
    let mut names: Vec<&str> = input.candidate_names.iter().map(String::as_str).collect();
    if names.is_empty() {
        names = vec![&input.search_name, &input.code];
    }
    let mut clean_title = None;
    if input.mode == ResolveMode::Full {
        let movie = input
            .movie_json
            .as_deref()
            .and_then(|text| parse(text).ok());
        let movie = movie.unwrap_or(Json::Null);
        if let Some(detail) = by_id(api, kind, &names, &movie) {
            return Some(Match {
                detail,
                exact: true,
            });
        }
        // 指定的编号没查成，不能用搜索结果代替；404 不算失败。
        if api.failures.any() {
            return None;
        }
    } else {
        clean_title = input.clean_title.clone();
    }
    let clean_title = clean_title.unwrap_or_else(|| {
        let mut titles = vec![input.search_name.as_str()];
        titles.extend(&names);
        clean_search_title(&titles)
    });
    if clean_title.is_empty() && input.mode == ResolveMode::Full {
        return None;
    }
    let query = TitleQuery {
        clean_title: &clean_title,
        folder_name: &input.search_name,
        code: &input.code,
    };
    let kinds = match &kind {
        Some(kind) => std::slice::from_ref(kind),
        None => &[Kind::Movie, Kind::Tv],
    };
    let detail = title_search(api, &query, kinds)?;
    Some(Match {
        detail,
        exact: false,
    })
}

fn titled<H: Host>(api: &mut Api<'_, H>, kind: Kind, id: &str) -> Option<Json> {
    fetch(api, kind, id).filter(|detail| detail.truthy("title").is_some())
}

fn by_id<H: Host>(
    api: &mut Api<'_, H>,
    kind: Option<Kind>,
    names: &[&str],
    movie: &Json,
) -> Option<Json> {
    if let Some(imdb_id) = names.iter().find_map(|name| extract_imdb_id(name)) {
        let detail = fetch_by_imdb(api, &imdb_id).filter(|detail| {
            let found = detail.get("media_type").and_then(Json::as_str);
            kind.is_none_or(|kind| found == Some(kind.as_str()))
        });
        if detail.is_some() || api.failures.any() {
            return detail;
        }
    }
    let token = first_tmdb_token(names);
    let Some(kind) = kind else {
        return auto_by_id(api, token?, names, movie);
    };
    let id = token
        .map(|token| token.id)
        .or_else(|| stored_id(movie, kind))?;
    let detail = titled(api, kind, &id.to_string());
    if detail.is_none() && !api.failures.any() {
        api.host
            .log(Level::Warn, "TMDB ID 精确匹配失败，fallback 到标题搜索");
    }
    detail
}

/// 影片行里已有的 TMDB ID；类型不同的不能用。
fn stored_id(movie: &Json, kind: Kind) -> Option<i64> {
    let id = movie.truthy("tmdb_id")?.py_str();
    let stored = movie.truthy("tmdb_type").map(Json::py_str);
    let stored = stored.unwrap_or_default();
    if !matches!(strip(&stored), "" | "None") && strip(&stored) != kind.as_str() {
        return None;
    }
    strip(&id).parse().ok()
}

/// 没有写明类型的 ID：本地线索差 4 分以上只查一种，否则两种都查，都存在时要求差 2 分。
/// 两种都查时，任何一种没查成就无法判断，返回 `None`。
fn auto_by_id<H: Host>(
    api: &mut Api<'_, H>,
    token: TmdbIdToken,
    names: &[&str],
    movie: &Json,
) -> Option<Json> {
    let id = token.id.to_string();
    let scores = media_type::scores(movie, names);
    if let Some(kind) = token
        .media_type
        .map(Kind::from)
        .or_else(|| scores.leader(4))
    {
        return titled(api, kind, &id);
    }
    let movie_detail = titled(api, Kind::Movie, &id);
    if api.failures.any() {
        return None;
    }
    let tv_detail = titled(api, Kind::Tv, &id);
    if api.failures.any() {
        return None;
    }
    match (movie_detail, tv_detail) {
        (Some(movie), Some(tv)) => match scores.leader(2) {
            Some(Kind::Tv) => Some(tv),
            Some(_) => Some(movie),
            None => None,
        },
        (movie, tv) => movie.or(tv),
    }
}

struct TitleQuery<'a> {
    clean_title: &'a str,
    folder_name: &'a str,
    code: &'a str,
}

impl TitleQuery<'_> {
    fn accepts(&self, row: &Json, query: &str) -> bool {
        candidate_title_matches(
            row.non_empty_str("title").unwrap_or(""),
            row.non_empty_str("original_title"),
            self.clean_title,
            query,
            Some(self.code),
        )
    }

    /// 首个匹配的候选。结果很少且搜索词足够具体时放宽：`anchor` 那次搜索直接取第一条。
    fn pick<'r>(&self, rows: &'r [Json], query: &str, anchor: Option<&str>) -> Option<&'r Json> {
        let relaxed = anchor == Some(query) && rows.len() <= 2 && is_specific_search_query(query);
        rows.iter()
            .take(EVALUATED)
            .find(|row| relaxed || self.accepts(row, query))
    }
}

fn title_search<H: Host>(
    api: &mut Api<'_, H>,
    title: &TitleQuery<'_>,
    kinds: &[Kind],
) -> Option<Json> {
    let mut names = vec![title.clean_title, title.folder_name, title.code];
    let queries = build_search_queries(&names);
    let anchor = queries.first().map(String::as_str);
    let mut original_titles: Vec<String> = Vec::new();
    for query in &queries {
        let mut best = None;
        for kind in kinds {
            let rows = search(api, *kind, query);
            let found = title.pick(&rows, query, anchor);
            // Python 记录到命中为止看过的原名，供别名搜索使用。
            for row in rows.iter().take(EVALUATED) {
                if let Some(original) = row.non_empty_str("original_title") {
                    if !original_titles.iter().any(|seen| seen == original) {
                        original_titles.push(original.to_string());
                    }
                }
            }
            best = best.or_else(|| found.map(|row| (*kind, id_of(row))));
        }
        if let Some((kind, id)) = best {
            return titled(api, kind, &id);
        }
    }
    let known: Vec<String> = queries.iter().map(|query| query.to_lowercase()).collect();
    original_titles.retain(|name| {
        let name = strip(name).to_lowercase();
        !name.is_empty() && !known.contains(&name)
    });
    original_titles.truncate(MAX_ALIASES);
    if original_titles.is_empty() {
        return None;
    }
    names.extend(original_titles.iter().map(String::as_str));
    let queries = build_search_queries(&names);
    let anchor = queries.first().map(String::as_str);
    let fresh = queries
        .iter()
        .filter(|query| !known.contains(&query.to_lowercase()));
    for query in fresh.take(MAX_ALIAS_QUERIES) {
        for kind in kinds {
            let rows = search(api, *kind, query);
            if let Some(row) = title.pick(&rows, query, anchor) {
                return titled(api, *kind, &id_of(row));
            }
        }
    }
    None
}

fn id_of(row: &Json) -> String {
    row.non_empty_str("source_id")
        .unwrap_or_default()
        .to_string()
}
