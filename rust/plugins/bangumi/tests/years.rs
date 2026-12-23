//! DIFF-139: entries of the same name are told apart by the year in the folder name.
//! DIFF-144: the year makes a short name worth searching for.

mod support;

use plugin_bangumi::api::search_url;
use plugin_bangumi::plugin::{BangumiScraper, ScrapeContext};
use support::{FakeHost, Tape};

fn context() -> ScrapeContext {
    ScrapeContext {
        scraper_name: "bangumi".to_owned(),
        bypass_cache: false,
        library_root: String::new(),
        media_type_hint: None,
    }
}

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
    let found = BangumiScraper.resolve(&mut host, &context(), folder, "");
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

/// Name, Chinese name and date.
type Row = (&'static str, &'static str, &'static str);

/// The index of the entry chosen among the anime, or of the live-action entry plus 10, and
/// the number of requests.
fn short(folder: &str, query: &str, anime: &[Row], live: &[Row]) -> (Option<String>, usize) {
    let tape = Tape::load();
    let mut host = FakeHost::new(&tape);
    for (kind, first, rows) in [("2", 0, anime), ("6", 10, live)] {
        let rows = rows
            .iter()
            .enumerate()
            .map(|(index, (name, name_cn, date))| {
                let id = first + index;
                let entry = format!(r#"{{"id": {id}, "name": "{name}", "name_cn": "{name_cn}""#);
                host.add_synthetic(
                    &format!("https://api.bgm.tv/v0/subjects/{id}"),
                    200,
                    &format!("{entry}}}"),
                );
                format!(r#"{entry}, "air_date": "{date}"}}"#)
            });
        let list = rows.collect::<Vec<_>>().join(",");
        let url = search_url(query, Some(kind));
        host.add_synthetic(&url, 200, &format!(r#"{{"list": [{list}]}}"#));
    }
    let found = BangumiScraper.resolve(&mut host, &context(), folder, "");
    let id = found.unwrap().map(|found| found.fields.source_id.unwrap());
    (id, host.request_keys().len())
}

const K: [Row; 4] = [
    ("K-ON!", "轻音少女", "2012-04-03"),
    ("K", "K", "2001-10-05"),
    ("K", "K", "2012-10-05"),
    ("K RETURN OF KINGS", "K 王者回归", "2015-10-02"),
];
const HER: [Row; 2] = [("彼女", "她们", "2013-01-01"), ("Her", "她", "2013-12-18")];

/// DIFF-144
#[test]
fn a_short_name_needs_the_exact_title_and_year() {
    for (folder, query, expected) in [
        ("K (2012)", "K", (Some("2"), 2)),
        ("K (2013)", "K", (Some("2"), 2)),
        ("她 (2013)", "她", (Some("11"), 3)),
        // The year does not fit.
        ("K (2015)", "K", (None, 2)),
        ("她 (2010)", "她", (None, 2)),
        // Without a year there is no search at all.
        ("K", "K", (None, 0)),
        ("她", "她", (None, 0)),
    ] {
        let (found, requests) = short(folder, query, &K, &HER);
        assert_eq!((found.as_deref(), requests), expected, "{folder}");
    }
}
