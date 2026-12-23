//! DIFF-139：同名的影片按名字里写的年份选。

mod support;

use plugin_support::types::{ResolveInput, ResolveMode, Scraper};
use plugin_tmdb::plugin::Tmdb;
use serde_json::{json, Value};
use support::{context, FakeHost};

/// 编号、片名、原名、日期。
type Row = (u32, &'static str, &'static str, &'static str);

const DUNES: [Row; 5] = [
    (1, "沙丘", "Dune", "2021-09-15"),
    (2, "沙丘3", "Dune: Part Three", "2026-12-16"),
    (3, "沙丘2", "Dune: Part Two", "2024-02-27"),
    (4, "沙丘", "Dune", "1984-12-14"),
    (5, "沙丘虫暴", "Planet Dune", "2021-02-01"),
];

fn host(searches: &[(&str, &str, &[Row])]) -> FakeHost {
    let mut host = FakeHost::new();
    for (kind, query, rows) in searches {
        let results: Vec<Value> = rows
            .iter()
            .map(|(id, title, original, date)| match *kind {
                "tv" => json!({"id": id, "name": title, "original_name": original, "first_air_date": date}),
                _ => json!({"id": id, "title": title, "original_title": original, "release_date": date}),
            })
            .collect();
        for id in rows.iter().map(|row| row.0) {
            host.answer_detail(kind, id, 200, "命中");
        }
        let path = format!("/search/{kind}?{query}");
        host.answer(&path, 200, json!({ "results": results }));
    }
    host
}

/// 选中的类型和编号，以及发出的搜索请求数。
fn pick(host: &mut FakeHost, scraper: &str, folder: &str, file: &str) -> (Option<String>, usize) {
    let input = ResolveInput {
        mode: ResolveMode::Full,
        search_name: folder.to_string(),
        clean_title: None,
        code: String::new(),
        candidate_names: Vec::new(),
        movie_json: Some(json!({ "path": format!("/media/{folder}/{file}") }).to_string()),
    };
    let found = Tmdb::resolve(host, &context(scraper), &input).expect("上游正常");
    let picked = found.map(|found| {
        assert!(!found.exact_match);
        let fields = found.fields;
        format!(
            "{}/{}",
            fields.tmdb_type.unwrap(),
            fields.source_id.unwrap()
        )
    });
    let is_search = |key: &&String| key.contains("/search/");
    (picked, host.keys().iter().filter(is_search).count())
}

fn film(host: &mut FakeHost, folder: &str, file: &str) -> (Option<String>, usize) {
    pick(host, "tmdb_movie", folder, file)
}

fn hit(id: &str) -> Option<String> {
    Some(id.to_string())
}

/// 录制里 1984 年的那部排在第四。
#[test]
fn a_file_name_tells_films_apart() {
    let run = |file: &str| {
        let mut host = FakeHost::new();
        host.answer_detail("movie", 841, 200, "沙丘");
        film(&mut host, "Dune", file)
    };
    assert_eq!(run("Dune.mkv"), (hit("movie/438631"), 1));
    assert_eq!(run("Dune (1984).mkv"), (hit("movie/841"), 1));
    assert_eq!(run("Dune.1985.1080p.mkv"), (hit("movie/841"), 1), "差一年");
    assert_eq!(run("Dune (2001).mkv"), (hit("movie/438631"), 1), "都不符");
    assert_eq!(run("Dune S01E01 (1984).mkv"), (hit("movie/438631"), 1));
}

#[test]
fn a_bracketed_year_is_a_search_parameter() {
    let title = "language=zh-CN&query=Dune";
    for (folder, wanted) in [("Dune (1984)", "movie/4"), ("Dune (1985) 2160p", "movie/4")] {
        let year = &folder[6..10];
        let query = format!("{title}&year={year}");
        let mut host = host(&[("movie", &query, &DUNES[3..4])]);
        assert_eq!(film(&mut host, folder, "a.mkv"), (hit(wanted), 1));
        assert_eq!(film(&mut host, folder, "a.mkv"), (hit(wanted), 1), "有缓存");
        let key = format!("tmdb_search:movie:Dune:year={year}");
        assert!(host.cache.contains_key(&key));
        assert!(!host.cache.contains_key("tmdb_search:movie:Dune"));
    }
}

/// 那一年没有合适的，就照旧搜片名，请求数和 Python 相同。
#[test]
fn a_wrong_year_still_finds_the_film() {
    let lower = "language=zh-CN&query=dune";
    let filtered = "language=zh-CN&query=Dune&year=1999";
    for rows in [&DUNES[..0], &DUNES[..1]] {
        let mut host = host(&[("movie", filtered, rows), ("movie", lower, &DUNES)]);
        let found = film(&mut host, "Dune (1999)", "a.mkv");
        assert_eq!(found, (hit("movie/1"), 2), "重映的年份不算");
    }
}

/// `沙丘 dune` 的录制里《沙丘行星》排在同年的《沙丘》前面。
#[test]
fn the_exact_title_wins_within_a_year() {
    let rows: [Row; 2] = [
        (7, "沙丘行星", "Planet Dune", "2021-01-29"),
        (1, "沙丘", "Dune", "2021-09-15"),
    ];
    let title = "%E6%B2%99%E4%B8%98%20Dune";
    let query = format!("language=zh-CN&query={title}&year=2021");
    let mut filtered = host(&[("movie", &query, &rows)]);
    let found = film(&mut filtered, "沙丘 Dune (2021)", "a.mkv");
    assert_eq!(found, (hit("movie/1"), 1));

    let mut recorded = FakeHost::new();
    recorded.answer(
        &format!("/search/movie?{query}"),
        200,
        json!({"results": []}),
    );
    let found = film(&mut recorded, "沙丘 Dune (2021)", "a.mkv");
    assert_eq!(found, (hit("movie/438631"), 2));
}

#[test]
fn a_year_without_brackets_may_belong_to_the_title() {
    let films: [Row; 1] = [(1, "神奇女侠1984", "Wonder Woman 1984", "2020-12-16")];
    let query = "language=zh-CN&query=Wonder%20Woman%201984";
    let mut host = host(&[("movie", query, &films)]);
    let found = film(&mut host, "Wonder.Woman.1984", "a.mkv");
    assert_eq!(found, (hit("movie/1"), 1));
}

const SHOWS: [Row; 2] = [
    (1, "Doctor Who", "Doctor Who", "1963-11-23"),
    (2, "Doctor Who", "Doctor Who", "2005-03-26"),
];

#[test]
fn series_go_by_their_first_year() {
    let plain = "language=zh-CN&query=Doctor%20Who";
    let filtered = format!("first_air_date_year=2005&{plain}");
    let run = |folder: &str, file: &str| {
        let mut host = host(&[("tv", plain, &SHOWS), ("tv", &filtered, &SHOWS[1..])]);
        pick(&mut host, "tmdb_tv", folder, file)
    };
    assert_eq!(run("Doctor Who (2005)", "S02E01.mkv"), (hit("tv/2"), 1));
    let file = "Doctor.Who.2005.S04E01.1080p.mkv";
    assert_eq!(run("Doctor Who", file), (hit("tv/2"), 1));
    // 这一集、这一季播出的年份，不是首播年份。
    let file = "Doctor.Who.S04E01.2005.1080p.mkv";
    assert_eq!(run("Doctor Who", file), (hit("tv/1"), 1));
    assert_eq!(run("Doctor Who", "Doctor Who (2005).mkv"), (hit("tv/1"), 1));
}

#[test]
fn the_year_of_a_later_season_is_ignored() {
    let query = "language=zh-CN&query=Doctor%20Who%20S04%202005";
    let mut host = host(&[("tv", query, &SHOWS)]);
    let found = pick(&mut host, "tmdb_tv", "Doctor Who S04 (2005)", "a.mkv");
    assert_eq!(found, (hit("tv/1"), 1));
}

#[test]
fn auto_prefers_the_type_whose_year_fits() {
    let dune: [Row; 1] = [(9, "沙丘魔堡", "Dune", "2000-12-03")];
    let query = "language=zh-CN&query=Dune";
    let run = |file: &str| {
        let mut host = host(&[("movie", query, &DUNES), ("tv", query, &dune)]);
        pick(&mut host, "auto", "Dune", file)
    };
    assert_eq!(run("Dune.mkv"), (hit("movie/1"), 2));
    assert_eq!(run("Dune (2000) S01E01.mkv"), (hit("tv/9"), 2));
    assert_eq!(run("Dune (1984).mkv"), (hit("movie/4"), 2));
}
