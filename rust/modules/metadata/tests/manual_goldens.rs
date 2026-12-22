//! 手动操作的金标：同一个数据库、同样的请求，响应和影片列与 Python 相同，已批准的差异除外。

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use axum::http::Method;
use sdk::testkit::TestApp;
use serde_json::{json, Map, Value};
use storage_api::CommandName;
use support::{delta, golden, nothing, repository, resolved, Movies, Rig, Seed};

type Delta = BTreeMap<String, Map<String, Value>>;

const MOVIE: &str = "fixtures/media/Anime/Movie [tmdbid=603]/Movie [tmdbid=603].mkv";
const PARTS: &str = "fixtures/media/Anime/Movie [tmdbid=603]/Parts";

/// 金标里的媒体库是相对路径，所以整个测试进程换到有这几个目录的地方。
fn enter_libraries() {
    static ENTERED: OnceLock<()> = OnceLock::new();
    ENTERED.get_or_init(|| {
        let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join("manual-goldens");
        for library in ["media", "neighbor", "disabled"] {
            std::fs::create_dir_all(directory.join("fixtures").join(library)).unwrap();
        }
        std::env::set_current_dir(directory).unwrap();
    });
}

fn statements<'a>(mut seed: Seed, list: impl IntoIterator<Item = &'a Value>) -> Seed {
    for statement in list {
        let params = statement[1].as_array().unwrap();
        seed = seed.statement(statement[0].as_str().unwrap(), params);
    }
    seed
}

async fn dataset(name: &str) -> Rig {
    enter_libraries();
    let setup = golden("metadata_manual/setup.json");
    let own = setup["dataset_sql"][name].as_array().into_iter().flatten();
    let common = setup["sql_in_order"].as_array().unwrap();
    let seed = statements(Seed::default(), common.iter().chain(own));
    let database = repository().join("fixtures/db/golden.db");
    let rig = Rig::build(Some(&database), seed, PathBuf::from("fixtures")).await;
    rig.artwork();
    rig
}

/// 影片的变化。`expected` 与 `actual` 里时间只看有没有变；封面缓存由 artwork 稍后写。
fn expected_delta(case: &Value, before: &Movies) -> Delta {
    let texts = golden("metadata_manual/text_values.json");
    let mut expected = Delta::new();
    for (path, columns) in case["movie_delta_by_path"].as_object().unwrap() {
        let mut row = Map::new();
        for (column, change) in columns.as_object().unwrap() {
            let after = &change["after"];
            let after = match after["text_sha256"].as_str() {
                Some(sha) => &texts[sha],
                None => after,
            };
            row.insert(column.clone(), after.clone());
        }
        if row.remove("cover_local").is_some() && !before[path]["cover_local"].is_null() {
            row.insert("cover_local".to_owned(), Value::Null);
        }
        expected.insert(path.clone(), row);
    }
    expected
}

fn without_times(delta: &mut Delta) {
    for row in delta.values_mut() {
        assert!(row.remove("updated_at").is_some());
    }
}

struct Outcome {
    status: u16,
    answer: Value,
    delta: Delta,
}

async fn run(app: &TestApp<metadata::Metadata>, rig: &Rig, case: &Value) -> Outcome {
    let request = &case["request"];
    let method = Method::from_bytes(request["method"].as_str().unwrap().as_bytes()).unwrap();
    let body = request.get("json").filter(|body| !body.is_null()).cloned();
    let before = rig.movies();
    let reply = app
        .request(method, request["path"].as_str().unwrap(), body)
        .await;
    let mut delta = delta(&before, &rig.movies());
    without_times(&mut delta);
    Outcome {
        status: reply.status.as_u16(),
        answer: reply.json(),
        delta,
    }
}

/// 逐条重放一个数据集，`approve` 按已批准的差异改写期望值。
async fn replay(name: &str, rig: &Rig, mut approve: impl FnMut(&str, &mut Outcome)) {
    let app = rig.app().await;
    for case in golden(&format!("metadata_manual/{name}.json"))
        .as_array()
        .unwrap()
    {
        let path = case["request"]["path"].as_str().unwrap();
        // 换封面和背景图归 artwork。
        if ["/cover", "/backdrop"]
            .iter()
            .any(|end| path.ends_with(end))
        {
            continue;
        }
        let label = case["case"].as_str().unwrap();
        let mut expected = Outcome {
            status: u16::try_from(case["response"]["status"].as_u64().unwrap()).unwrap(),
            answer: case["response"]["json"].clone(),
            delta: expected_delta(case, &rig.movies()),
        };
        without_times(&mut expected.delta);
        approve(label, &mut expected);
        let actual = run(&app, rig, case).await;
        assert_eq!(actual.answer, expected.answer, "{label}");
        assert_eq!(actual.status, expected.status, "{label}");
        assert_eq!(json!(actual.delta), json!(expected.delta), "{label}");
    }
}

/// Python 把照抄的演职员又编码了一次，复制到的是一段文本而不是列表（DIFF-075）。
fn decode_copied_people(expected: &mut Outcome) {
    let first = format!("{PARTS}/A [tmdbid=603]/part-a.mkv");
    let copies = expected
        .delta
        .iter_mut()
        .filter(|(path, _)| **path != first);
    for (_, row) in copies {
        for people in ["cast", "crew"] {
            let twice = row[people].as_str().unwrap();
            row[people] = serde_json::from_str::<String>(twice).unwrap().into();
        }
    }
}

fn refuse(expected: &mut Outcome, detail: &str) {
    expected.status = 400;
    expected.answer = json!({ "detail": detail });
    expected.delta.clear();
}

// DIFF-072、DIFF-087：单片操作只改点选的影片，Python 连同目录和子目录一起改。
#[tokio::test(flavor = "multi_thread")]
async fn a_single_movie() {
    let only_selected = |expected: &mut Outcome| {
        assert_eq!(expected.delta.len(), 3);
        expected.delta.retain(|path, _| path == MOVIE);
    };
    let rig = dataset("movie_rescrape").await;
    replay("movie_rescrape", &rig, |case, expected| {
        if case == "movie_rescrape_exact_id" {
            only_selected(expected);
            assert_eq!(expected.answer["affected"], 3);
            expected.answer["affected"] = json!(1);
        }
    })
    .await;
    let rig = dataset("movie_manual").await;
    replay("movie_manual", &rig, |case, expected| {
        if case == "movie_manual_explicit_id" {
            only_selected(expected);
        }
    })
    .await;
}

// DIFF-075：第一个子目录的演职员照抄给其他子目录时只编码一次。
// DIFF-086：总数是目录和子目录里的全部正片，完成数是真正写入的影片。
#[tokio::test(flavor = "multi_thread")]
async fn a_whole_folder() {
    let rig = dataset("folder_rescrape").await;
    replay("folder_rescrape", &rig, |case, expected| {
        if case == "folder_rescrape_exact" {
            assert_eq!(expected.answer["total"], 1);
            expected.answer["total"] = json!(3);
        }
    })
    .await;
    let rig = dataset("folder_recursive").await;
    replay("folder_recursive", &rig, |_, expected| {
        decode_copied_people(expected);
    })
    .await;
    let rig = dataset("folder_manual").await;
    replay("folder_manual", &rig, |_, _| ()).await;
}

// DIFF-075、DIFF-086：有子目录没写进去时，完成数比总数少。
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_is_partly_refused() {
    let rig = dataset("recursive_failure").await;
    let storaged = Arc::clone(&rig.storaged);
    let refused = format!("{PARTS}/B").replace("fixtures/media/", "");
    let apply = move |args: &Value| {
        if args["folder_levels"] == *refused {
            return Err((400, "invalid_arguments".to_owned()));
        }
        tokio::task::block_in_place(|| storaged.run(CommandName::MetadataApplyScraped, args))
    };
    rig.world.storaged().on("metadata.apply_scraped", apply);
    replay("recursive_failure", &rig, |_, expected| {
        assert_eq!(expected.answer["rescraped"], 3);
        expected.answer["rescraped"] = json!(2);
        decode_copied_people(expected);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_chain_of_a_manual_search() {
    let rig = dataset("manual_chain").await;
    replay("manual_chain", &rig, |_, _| ()).await;
}

// DIFF-083：第 0 季也去取分集。这几个文件没有集号，所以写入的列与 Python 相同。
#[tokio::test(flavor = "multi_thread")]
async fn season_zero_is_looked_up_everywhere() {
    let rig = dataset("season_zero").await;
    replay("season_zero", &rig, |_, _| ()).await;
    let seasons = rig.plugins.calls_of("tmdb", "extras");
    let seasons: Vec<_> = seasons.iter().map(|call| &call["args_json"]).collect();
    let wanted = json!({ "series_id": 1399, "season_num": 0 }).to_string();
    assert_eq!(seasons, [&wanted, &wanted, &wanted]);
}

// DIFF-084：目录里没有影片时直接提示，不取资料。
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_without_movies() {
    let rig = dataset("empty_folder").await;
    replay("empty_folder", &rig, |_, expected| {
        assert_eq!(expected.status, 200);
        refuse(expected, "No movies found in folder");
    })
    .await;
    assert_eq!(rig.plugins.calls(), []);
    assert_eq!(rig.applied(), Vec::<Value>::new());
}

// DIFF-082：`null` 的编号与没填一样。
#[tokio::test(flavor = "multi_thread")]
async fn searching_and_applying_a_candidate() {
    let rig = dataset("search_apply").await;
    replay("search_apply", &rig, |case, expected| {
        if case == "apply_null_source_id" {
            assert_eq!(
                expected.answer["detail"],
                "Failed to fetch detail from none"
            );
            refuse(expected, "folder and source_id required");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bangumi_libraries_fall_back_to_titles() {
    let rig = dataset("keyword_aliases").await;
    let host = rig.world.host();
    rig.plugins.script(host, "bangumi", |_| Some(nothing()));
    let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    rig.plugins.script(host, "tmdb", move |call| {
        let (input, scraper) = (&call["input"], &call["ctx"]["scraper_name"]);
        assert_eq!(input["mode"], "title-search");
        let kind = scraper.as_str().unwrap().trim_start_matches("tmdb_");
        let asked = [&input["clean_title"], &input["search_name"], &input["code"]];
        let mut seen = seen.lock().unwrap();
        seen.push(json!([asked[0], asked[1], asked[2], kind]));
        // 第一部影片的剧集搜索有结果，目录的只有电影搜索有。
        let is_found = seen.len() != 2;
        let title = json!({ "title": "Offline title match" });
        Some(if is_found {
            resolved(title, false, true)
        } else {
            nothing()
        })
    });
    replay("keyword_aliases", &rig, |_, _| ()).await;
    let cases = golden("metadata_manual/keyword_aliases.json");
    let cases = cases.as_array().unwrap().iter();
    let expected =
        cases.flat_map(|case| case["stub_title_search_args"].as_array().unwrap().clone());
    assert_eq!(*asked.lock().unwrap(), expected.collect::<Vec<_>>());
}

#[tokio::test(flavor = "multi_thread")]
async fn pictures_to_choose_from() {
    for name in ["alternatives", "backdrops", "detail_projection"] {
        let rig = dataset(name).await;
        replay(name, &rig, |_, _| ()).await;
    }
}
