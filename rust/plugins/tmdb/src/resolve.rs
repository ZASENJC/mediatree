//! TMDB 单来源解析：IMDB ID → TMDB ID → 标题搜索。跨来源回退归 metadata。

use crate::api::Api;
use crate::detail::{fetch, fetch_by_imdb, search, Kind};
use crate::media_type;
use mt_naming::py::{path_stem, strip};
use mt_naming::{
    build_search_queries, candidate_title_matches, clean_search_title, extract_imdb_id,
    first_tmdb_token, is_exact_title, is_specific_search_query, release_year, short_title,
    ReleaseYear, TmdbIdToken, YearFit, YearOf,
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
    let movie = input
        .movie_json
        .as_deref()
        .and_then(|text| parse(text).ok());
    let movie = movie.unwrap_or(Json::Null);
    let mut clean_title = None;
    if input.mode == ResolveMode::Full {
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
    let query = TitleQuery {
        clean_title: &clean_title,
        folder_name: &input.search_name,
        code: &input.code,
        file_name: movie.non_empty_str("path").map_or("", path_stem),
    };
    let kinds = match &kind {
        Some(kind) => std::slice::from_ref(kind),
        None => &[Kind::Movie, Kind::Tv],
    };
    // 一两个字的片名，电影和剧集里常常都有，所以本地看得出是哪一种时只查那一种。
    let local = kind.or_else(|| media_type::scores(&movie, &names).leader(4));
    let likely = local.as_ref().map_or(kinds, std::slice::from_ref);
    let detail = short_title_search(api, &query, likely).or_else(|| {
        let is_nameless = clean_title.is_empty() && input.mode == ResolveMode::Full;
        (!is_nameless).then(|| title_search(api, &query, kinds))?
    })?;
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
    file_name: &'a str,
}

/// 一次搜索。
struct Search<'a> {
    query: &'a str,
    year: Option<i64>,
    /// 只查 `year` 那一年的。
    is_filtered: bool,
    /// 只接受年份相符的。
    is_strict: bool,
}

impl Search<'_> {
    fn run<H: Host>(&self, api: &mut Api<'_, H>, kind: Kind) -> Vec<Json> {
        let year = self.year.filter(|_| self.is_filtered);
        search(api, kind, self.query, year)
    }
}

impl TitleQuery<'_> {
    /// 名字里写的上映年份或首播年份（DIFF-139）。某一季、某一集播出的年份不算：
    /// 按它选会选到那年开播的另一部剧。
    fn year(&self, kind: Kind) -> Option<ReleaseYear> {
        let folder = release_year(self.folder_name);
        let file = release_year(self.file_name);
        if kind == Kind::Movie {
            let mut years = [folder, file].into_iter().flatten();
            return years.find(|year| year.of == YearOf::Work);
        }
        folder
            .filter(|year| year.of != YearOf::Season)
            .or(file.filter(|year| year.of == YearOf::Series))
    }

    /// 太短、平时不搜的片名，和名字里写的年份（DIFF-144）。目录名能搜索时不看文件名。
    fn short(&self, kind: Kind) -> Option<(String, i64)> {
        let of_file = || {
            let is_searchable = !build_search_queries(&[self.folder_name]).is_empty();
            short_title(self.file_name).filter(|_| !is_searchable)
        };
        let (title, stated) = short_title(self.folder_name).or_else(of_file)?;
        (self.year(kind) == Some(stated)).then_some((title, stated.year))
    }

    /// `Dune 1984` 这样的搜索词在 TMDB 上搜不到，改用年份参数，请求数不变。没有括号的年份
    /// 可能是片名的一部分（`Wonder Woman 1984`），照旧搜原文。
    fn search<'q>(&self, kind: Kind, query: &'q str) -> Search<'q> {
        let stated = self.year(kind);
        let title = stated
            .filter(|stated| stated.is_bracketed)
            .and_then(|stated| {
                let title = query.strip_suffix(&stated.year.to_string())?;
                title.strip_suffix(' ')
            });
        Search {
            query: title.unwrap_or(query),
            year: stated.map(|stated| stated.year),
            is_filtered: title.is_some(),
            // 重映也算在 TMDB 的年份里，所以年份参数的结果还要再看一次日期。
            is_strict: title.is_some() || self.short(kind).is_some(),
        }
    }

    fn accepts(&self, row: &Json, query: &str) -> bool {
        candidate_title_matches(
            row.non_empty_str("title").unwrap_or(""),
            row.non_empty_str("original_title"),
            self.clean_title,
            query,
            Some(self.code),
        )
    }

    /// 首个匹配的候选，年份相符的优先，其中片名完全相同的更优先（`沙丘 Dune (2021)` 不是
    /// 同年的《沙丘行星》）。结果很少且搜索词足够具体时放宽：第一个搜索词（`is_anchor`）
    /// 直接取第一条。
    fn pick(&self, rows: &[Json], search: &Search<'_>, is_anchor: bool) -> Option<Pick> {
        let query = search.query;
        let relaxed = is_anchor && rows.len() <= 2 && is_specific_search_query(query);
        let fitting = rows.iter().enumerate().filter_map(|(index, row)| {
            let fit = year_fit(row, search.year);
            let is_considered = fit != YearFit::Other || (index < EVALUATED && !search.is_strict);
            let rank = (
                fit,
                fit != YearFit::Other && !is_named(row, self.clean_title),
            );
            (is_considered && (relaxed || self.accepts(row, query))).then(|| (rank, id_of(row)))
        });
        fitting.min_by_key(|(rank, _)| *rank)
    }
}

/// 年份和片名相符的程度，越小越好；以及编号。
type Pick = ((YearFit, bool), String);

fn year_fit(row: &Json, year: Option<i64>) -> YearFit {
    YearFit::of(year, row.non_empty_str("release_date").unwrap_or(""))
}

fn is_named(row: &Json, name: &str) -> bool {
    let titles = ["title", "original_title"].map(|key| row.non_empty_str(key).unwrap_or(""));
    titles.iter().any(|title| is_exact_title(title, name))
}

fn id_of(row: &Json) -> String {
    row.non_empty_str("source_id")
        .unwrap_or_default()
        .to_string()
}

/// `It (2017)`：片名太短，搜出来什么都有，所以只接受片名完全相同、年份也相符的（DIFF-144）。
/// TMDB 只查那一年的，差一年的要不带年份再查一次。
fn short_title_search<H: Host>(
    api: &mut Api<'_, H>,
    title: &TitleQuery<'_>,
    kinds: &[Kind],
) -> Option<Json> {
    for is_filtered in [true, false] {
        let mut best: Option<(YearFit, Kind, String)> = None;
        for kind in kinds {
            let Some((query, year)) = title.short(*kind) else {
                continue;
            };
            let rows = search(api, *kind, &query, is_filtered.then_some(year));
            for row in rows.iter().filter(|row| is_named(row, &query)) {
                let fit = year_fit(row, Some(year));
                let is_better = best.as_ref().is_none_or(|(best, ..)| fit < *best);
                if fit != YearFit::Other && is_better {
                    best = Some((fit, *kind, id_of(row)));
                }
            }
        }
        if let Some((_, kind, id)) = best {
            return titled(api, kind, &id);
        }
    }
    None
}

fn title_search<H: Host>(
    api: &mut Api<'_, H>,
    title: &TitleQuery<'_>,
    kinds: &[Kind],
) -> Option<Json> {
    let mut names = vec![title.clean_title, title.folder_name, title.code];
    let queries = build_search_queries(&names);
    let anchor = queries.first();
    let mut original_titles: Vec<String> = Vec::new();
    for query in &queries {
        let mut best: Option<(Kind, Pick)> = None;
        for kind in kinds {
            let search = title.search(*kind, query);
            let rows = search.run(api, *kind);
            let found = title.pick(&rows, &search, anchor == Some(query));
            // Python 记录到命中为止看过的原名，供别名搜索使用。
            for row in rows.iter().take(EVALUATED).filter(|_| !search.is_filtered) {
                if let Some(original) = row.non_empty_str("original_title") {
                    if !original_titles.iter().any(|seen| seen == original) {
                        original_titles.push(original.to_string());
                    }
                }
            }
            if let Some(found) = found {
                if best.as_ref().is_none_or(|(_, best)| found.0 < best.0) {
                    best = Some((*kind, found));
                }
            }
        }
        if let Some((kind, (_, id))) = best {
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
    let anchor = queries.first();
    let fresh = queries
        .iter()
        .filter(|query| !known.contains(&query.to_lowercase()));
    for query in fresh.take(MAX_ALIAS_QUERIES) {
        for kind in kinds {
            let search = title.search(*kind, query);
            let rows = search.run(api, *kind);
            if let Some((_, id)) = title.pick(&rows, &search, anchor == Some(query)) {
                return titled(api, *kind, &id);
            }
        }
    }
    None
}
