//! DIFF-139：同名的影片按名字里写的年份选。DIFF-144：片名很短时靠年份搜索。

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

fn input(folder: &str, file: &str) -> ResolveInput {
    ResolveInput {
        mode: ResolveMode::Full,
        search_name: folder.to_string(),
        clean_title: None,
        code: String::new(),
        candidate_names: Vec::new(),
        movie_json: Some(json!({ "path": format!("/media/{folder}/{file}") }).to_string()),
    }
}

/// 选中的类型和编号，以及发出的搜索请求数。
fn pick(host: &mut FakeHost, scraper: &str, folder: &str, file: &str) -> (Option<String>, usize) {
    resolve(host, scraper, &input(folder, file))
}

fn resolve(host: &mut FakeHost, scraper: &str, input: &ResolveInput) -> (Option<String>, usize) {
    let found = Tmdb::resolve(host, &context(scraper), input).expect("上游正常");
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

/// DIFF-144。`query` 已编码。
fn short(
    folder: &str,
    query: &str,
    that_year: &[Row],
    any_year: &[Row],
) -> (Option<String>, usize) {
    let year = folder.trim_end_matches(')').rsplit('(').next().unwrap();
    let plain = format!("language=zh-CN&query={query}");
    let filtered = format!("{plain}&year={year}");
    let searches = [
        ("movie", filtered.as_str(), that_year),
        ("movie", &plain, any_year),
    ];
    film(&mut host(&searches), folder, "a.mkv")
}

const IT: Row = (1, "小丑回魂", "It", "2017-09-06");
const NAMESAKES: [Row; 6] = [
    (11, "它在身后", "It Follows", "2017-03-13"),
    (12, "黑夜降临", "It Comes at Night", "2017-06-09"),
    (13, "It", "It", "1990-11-18"),
    (14, "It's", "It's", "2017-01-01"),
    (15, "她", "Her", "2017-01-01"),
    (16, "F", "F", "2017-01-01"),
];

/// DIFF-144：英文、中文和数字片名，请求带上年份。
#[test]
fn a_short_title_is_searched_for_with_its_year() {
    let mut rows = NAMESAKES.to_vec();
    rows.push(IT);
    assert_eq!(
        short("It (2017)", "It", &rows, &[]),
        (hit("movie/1"), 1),
        "排在第七"
    );
    let her: [Row; 2] = [
        (2, "她们", "Shes", "2013-01-01"),
        (3, "她", "Her", "2013-12-18"),
    ];
    assert_eq!(
        short("她 (2013)", "%E5%A5%B9", &her, &[]),
        (hit("movie/3"), 1)
    );
    let both = "%E5%A5%B9%20Her";
    assert_eq!(short("她 Her (2013)", both, &her, &[]), (hit("movie/3"), 1));
    let nine: [Row; 2] = [
        (4, "第九区", "District 9", "2009-08-05"),
        (5, "机器人9号", "9", "2009-08-19"),
    ];
    assert_eq!(short("9 (2009)", "9", &nine, &[]), (hit("movie/5"), 1));

    // 只写在文件名里。
    let mut host = host(&[("movie", "language=zh-CN&query=It&year=2017", &[IT])]);
    assert_eq!(
        film(&mut host, "It", "It (2017) 1080p.mkv"),
        (hit("movie/1"), 1)
    );
}

/// DIFF-144：重映、上映地不同的，年份参数查不到，再不带年份查一次。
#[test]
fn a_short_title_may_be_one_year_off() {
    for folder in ["It (2016)", "It (2018)"] {
        assert_eq!(short(folder, "It", &[], &[IT]), (hit("movie/1"), 2));
        assert_eq!(short(folder, "It", &[IT], &[]), (hit("movie/1"), 1));
    }
}

/// DIFF-144：年份对不上，或者片名不完全相同，仍是没有找到。
#[test]
fn a_short_title_accepts_nothing_else() {
    for folder in ["It (2015)", "It (2019)"] {
        assert_eq!(short(folder, "It", &[IT], &[IT]), (None, 2), "{folder}");
    }
    assert_eq!(short("It (2017)", "It", &NAMESAKES, &NAMESAKES), (None, 2));
    assert_eq!(short("F9 (2017)", "F9", &NAMESAKES, &NAMESAKES), (None, 2));
    assert_eq!(
        short("她2 (2017)", "%E5%A5%B92", &NAMESAKES, &NAMESAKES),
        (None, 2)
    );
}

/// DIFF-144：没有写年份的，或者年份没有括号的，照旧不搜。
#[test]
fn a_short_title_without_a_year_is_not_searched_for() {
    for folder in ["It", "她", "9", "It 2017", "300.2006"] {
        assert_eq!(film(&mut host(&[]), folder, "a.mkv"), (None, 0), "{folder}");
    }
}

/// DIFF-144：文件名里只剩压制组时，Python 的搜索结果不看片名和年份。
#[test]
fn a_release_group_is_no_match_for_a_short_title() {
    let wrong: [Row; 1] = [(6, "潜望镜", "Up Periscope", "1959-03-04")];
    let query = |text: &str| format!("language=zh-CN&query={text}");
    let mut host = host(&[
        ("movie", &query("Up&year=2009"), &[]),
        ("movie", &query("Up"), &wrong),
        ("movie", &query("Up%202009%20SPARKS"), &wrong),
        ("movie", &query("up%20p%20sparks"), &wrong),
        ("movie", &query("up%20sparks"), &wrong),
        ("movie", &query("Up%20Periscope"), &wrong),
    ]);
    let file = "Up.2009.1080p.BluRay.x264-SPARKS";
    let mut input = input("Up (2009)", &format!("{file}.mkv"));
    input.candidate_names.push(file.to_string());
    assert_eq!(resolve(&mut host, "tmdb_movie", &input).0, None);
}

/// DIFF-144：`1917` 不是年份，也不是集号。
#[test]
fn a_number_is_a_title() {
    let rows: [Row; 2] = [
        (7, "1917年", "1917: Seventeen", "2019-01-01"),
        (8, "1917", "1917", "2019-12-25"),
    ];
    let query = "language=zh-CN&query=1917&year=2019";
    let mut host = host(&[("movie", query, &rows)]);
    let found = film(&mut host, "1917 (2019)", "1917 (2019).mkv");
    assert_eq!(found, (hit("movie/8"), 1));

    // DIFF-035：年份没有括号的，和别的片名一样搜。
    let mut host = self::host(&[("movie", "language=zh-CN&query=1917", &rows)]);
    let found = film(&mut host, "1917.2019.1080p", "a.mkv");
    assert_eq!(found, (hit("movie/8"), 1));
}

/// DIFF-144：有集号的只查剧集，免得配成同名的影片。
#[test]
fn short_series_are_not_films() {
    let shows: [Row; 2] = [(9, "V", "V", "1984-10-26"), (10, "V", "V", "2009-11-03")];
    let query = "first_air_date_year=2009&language=zh-CN&query=V";
    for (folder, file) in [("V (2009)", "V.S01E01.mkv"), ("V", "V (2009) S01E01.mkv")] {
        let mut host = host(&[("tv", query, &shows)]);
        assert_eq!(
            pick(&mut host, "auto", folder, file),
            (hit("tv/10"), 1),
            "{folder}"
        );
    }
}
