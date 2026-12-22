//! 并季：TMDB 把本地的几季合成一季时，按前面各季已匹配的集数推算偏移。
//!
//! 期望值由 `fixtures/season_merge.py` 运行 Python 后端得到。

mod support;

use serde_json::{json, Value};
use support::{found, nothing, resolved, Rig, Seed};

const ROOT: &str = "/media/tv";

fn scenarios() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/season_merge.json")).unwrap()
}

/// 整库刮削一次。TMDB 的回答与 `season_merge.py` 里的相同。
async fn scrape(scenario: &Value) -> Rig {
    let mut seed = Seed::default().library(ROOT, "tmdb_tv");
    for movie in scenario["movies"].as_array().unwrap() {
        let extra = match movie.get("tmdb_episode") {
            Some(episode) => json!({ "title": "剧", "cover_remote": "u", "tmdb_id": 7,
                "tmdb_type": "tv", "tmdb_season": movie["tmdb_season"], "tmdb_episode": episode }),
            None => json!({}),
        };
        let text = |key: &str| movie[key].as_str().unwrap();
        seed = seed.movie(ROOT, text("folder"), text("file"), &extra);
    }
    let rig = Rig::new(seed).await;
    rig.artwork();
    let seasons = scenario["tmdb"].clone();
    rig.plugins.script(rig.world.host(), "tmdb", move |call| {
        let args = call["args_json"].as_str().unwrap_or("{}");
        let args: Value = serde_json::from_str(args).unwrap();
        let season = args["season_num"].to_string();
        Some(match call["kind"].as_str() {
            None => {
                let numbers = seasons.as_object().unwrap().keys();
                let numbers: Vec<_> = numbers
                    .map(|number| json!({ "season_number": number.parse::<i64>().unwrap() }))
                    .collect();
                resolved(
                    json!({ "title": "剧", "tmdb-id": 7, "tmdb-type": "tv", "source-id": "7",
                        "scraper-source": "tmdb", "cast": [{ "name": "全剧演员" }],
                        "scraper-raw": json!({ "seasons": numbers }).to_string() }),
                    true,
                    false,
                )
            }
            Some("episode") => {
                let name = format!("第 {} 集演员", args["ep_num"]);
                found(json!({ "cast": [{ "name": name }], "crew": [] }))
            }
            Some("season") => match seasons[&season].as_array() {
                Some(episodes) => {
                    let episodes = episodes.iter().map(|n| {
                        let still = format!("https://image.tmdb.org/{season}-{n}.jpg");
                        json!({ "episode_number": n, "name": format!("第 {n} 集"), "still_path": still })
                    });
                    found(json!({ "episodes": episodes.collect::<Vec<_>>() }))
                }
                None => nothing(),
            },
            Some(other) => panic!("{other}"),
        })
    });
    let _app = rig.app().await;
    rig.scanned(ROOT, "startup");
    rig.finished(1).await;
    rig
}

fn actors(cast: &Value) -> Vec<Value> {
    let cast: Value = serde_json::from_str(cast.as_str().unwrap_or("[]")).unwrap();
    let people = cast.as_array().unwrap().iter();
    people.map(|person| person["name"].clone()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn merged_seasons_match_python() {
    for scenario in scenarios() {
        let movies = scrape(&scenario).await.movies();
        for (file, expected) in scenario["expected"].as_object().unwrap() {
            let actual = &movies[&format!("{ROOT}/{file}")];
            for (column, expected) in expected.as_object().unwrap() {
                let label = format!("{} {file} {column}", scenario["name"]);
                if column == "cast" {
                    assert_eq!(actors(&actual[column]), actors(expected), "{label}");
                } else {
                    assert_eq!(actual[column], *expected, "{label}");
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_season_tmdb_knows_is_never_merged() {
    let scenarios = scenarios();
    let known = scenarios
        .iter()
        .filter(|scenario| !scenario["tmdb"]["2"].is_null() && scenario["tmdb"]["3"].is_null());
    let mut checked = 0;
    for scenario in known {
        let rig = scrape(scenario).await;
        let calls = rig.plugins.calls_of("tmdb", "extras").into_iter();
        let mut seasons: Vec<_> = calls
            .filter(|call| call["kind"] == "season")
            .map(|call| call["args_json"].as_str().unwrap().to_owned())
            .collect();
        seasons.sort();
        // 每个目录只查自己的那一季。合并会再查一次第 1 季。
        assert_eq!(seasons.len(), 2, "{} {seasons:?}", scenario["name"]);
        assert!(seasons[0].contains(r#""season_num":1"#), "{seasons:?}");
        assert!(seasons[1].contains(r#""season_num":2"#), "{seasons:?}");
        checked += 1;
    }
    assert_eq!(checked, 2);
}
