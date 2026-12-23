//! DIFF-139: entries of the same name are told apart by the year in the folder name.

mod support;

use plugin_bangumi::api::search_url;
use plugin_bangumi::plugin::{BangumiScraper, ScrapeContext};
use support::{FakeHost, Tape};

/// The dates of the entries a search returns, best match first; all share one name.
fn pick(folder: &str, query: &str, dates: &[&str]) -> (usize, usize) {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    let rows = dates.iter().enumerate().map(|(index, date)| {
        format!(r#"{{"id": {index}, "name": "Show", "name_cn": "某部剧", "air_date": "{date}"}}"#)
    });
    let list = rows.collect::<Vec<_>>().join(",");
    host.add_synthetic(
        &search_url(query, None),
        200,
        &format!(r#"{{"list": [{list}]}}"#),
    );
    for index in 0..dates.len() {
        let url = format!("https://api.bgm.tv/v0/subjects/{index}");
        let body = format!(r#"{{"id": {index}, "name": "Show", "name_cn": "某部剧"}}"#);
        host.add_synthetic(&url, 200, &body);
    }
    let context = ScrapeContext {
        scraper_name: "bangumi".to_owned(),
        bypass_cache: false,
        library_root: String::new(),
        media_type_hint: None,
    };
    let found = BangumiScraper.resolve(&mut host, &context, folder, "");
    let id = found.unwrap().unwrap().fields.source_id.unwrap();
    (id.parse().unwrap(), host.request_keys().len())
}

const DATES: [&str; 5] = ["2019-01-05", "2021-01-05", "", "2008-04-03", "2023-10-01"];

#[test]
fn the_year_in_the_name_decides_between_namesakes() {
    for (folder, query, expected) in [
        ("某部剧 (2008)", "某部剧 2008", 3),
        ("某部剧 (2009)", "某部剧 2009", 3),
        ("某部剧 (2022)", "某部剧 2022", 1),
        ("某部剧 (1999)", "某部剧 1999", 0),
        // Bangumi lists every season by itself.
        ("某部剧 第二季 (2023)", "某部剧 第二季 2023", 4),
        ("某部剧 (2008) S02", "某部剧 2008 S02", 0),
    ] {
        assert_eq!(pick(folder, query, &DATES), (expected, 2), "{folder}");
    }
}
