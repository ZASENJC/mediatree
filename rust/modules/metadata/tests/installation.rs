//! 真实的 host、storaged、gateway 和插件进程，查各部分的接口是否对得上。
//! 结果是否正确由其他测试逐条核对。

mod support;

use std::fs;
use std::io::{Cursor, Write as _};

use sdk::web::percent_encode;
use serde_json::{json, Map, Value};
use support::{component, repository, Installation, Seed, TOKEN};
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

const FILMS: &str = "/media/films";
const SHOWS: &str = "/media/shows";
const ANIME: &str = "/media/anime";
const JAV: &str = "/media/jav";

fn movie(home: &Installation, path: &str) -> Map<String, Value> {
    home.movies()[path].clone()
}

/// 对 `path` 的单片操作。
fn on_movie(home: &Installation, path: &str, verb: &str, body: &Value) -> Value {
    let id = &movie(home, path)["id"];
    post(home, &format!("/api/movies/{id}/{verb}"), body)
}

fn post(home: &Installation, path: &str, body: &Value) -> Value {
    let (status, answer) = home.post(path, body);
    assert_eq!(status, 200, "{path}: {answer}");
    answer
}

fn columns(row: &Map<String, Value>, names: &[&str]) -> Value {
    names.iter().map(|&name| row[name].clone()).collect()
}

const EPISODE: [&str; 4] = ["tmdb_id", "tmdb_season", "tmdb_episode", "episode_title"];

#[test]
fn every_manual_operation_works_with_the_shipped_plugins() {
    let show = "TV [tmdbid=tv:1399]";
    let none = json!({});
    let seed = Seed::default()
        .library(FILMS, "tmdb_movie")
        .library(SHOWS, "tmdb_tv")
        .library(ANIME, "bangumi")
        .library(JAV, "javdatabase")
        .movie(FILMS, "The Matrix", "a.mkv", &none)
        .movie(FILMS, "别的片名", "b.mkv", &none)
        .movie(FILMS, "待选", "c.mkv", &none)
        .movie(SHOWS, &format!("{show}/Season 1"), "S01E01.mkv", &none)
        .movie(SHOWS, &format!("{show}/Season 1"), "S01E02.mkv", &none)
        .movie(SHOWS, &format!("{show}/Season 2"), "S02E01.mkv", &none)
        .movie(SHOWS, "权游/Season 1", "S01E03.mkv", &none)
        .movie(ANIME, "白箱", "1.mkv", &none)
        .movie(
            JAV,
            "SSIS-001",
            "SSIS-001.mkv",
            &json!({ "code": "SSIS-001" }),
        );
    let home = Installation::start(&seed);

    // 单片重刮
    let film = format!("{FILMS}/The Matrix/a.mkv");
    let answer = on_movie(&home, &film, "rescrape", &Value::Null);
    let expected =
        json!({ "ok": true, "affected": 1, "source": "tmdb_movie", "title": "黑客帝国" });
    assert_eq!(answer, expected);
    let row = movie(&home, &film);
    let names = ["title", "tmdb_id", "tmdb_type", "release_date"];
    assert_eq!(
        columns(&row, &names),
        json!(["黑客帝国", 603, "movie", "1999-03-31"])
    );
    assert!(row["cast"].as_str().unwrap().contains("基努·里维斯"));

    // 按编号匹配
    let film = format!("{FILMS}/别的片名/b.mkv");
    let choice = json!({ "scraper": "tmdb_movie", "source_id": 603 });
    on_movie(&home, &film, "manual-scrape", &choice);
    assert_eq!(movie(&home, &film)["title"], "黑客帝国");
    let episode = format!("{SHOWS}/权游/Season 1/S01E03.mkv");
    let choice = json!({ "scraper": "tmdb_tv", "source_id": 1399 });
    on_movie(&home, &episode, "manual-scrape", &choice);
    let row = movie(&home, &episode);
    assert_eq!(columns(&row, &EPISODE), json!([1399, 1, 3, "雪诺大人"]));

    // 搜索候选，再应用选中的
    let search = json!({ "query": "The Matrix", "scraper": "tmdb_movie", "media_root": FILMS });
    let found = post(&home, "/api/search-scrape", &search);
    assert_eq!(found.get("errors"), None);
    let candidate = &found["results"][0];
    assert_eq!(candidate["source_id"], "603", "{found}");
    let mut choice = json!({ "folder": "待选", "media_root": FILMS });
    for key in ["source", "source_id", "media_type"] {
        choice[key] = candidate[key].clone();
    }
    post(&home, "/api/apply-folder-scrape", &choice);
    assert_eq!(
        movie(&home, &format!("{FILMS}/待选/c.mkv"))["title"],
        "黑客帝国"
    );

    // 目录重刮
    let folder = |root: &str, folder: &str| {
        let body = json!({ "folder": folder, "media_root": root });
        post(&home, "/api/rescrape-folder", &body);
    };
    folder(SHOWS, show);
    for (file, expected) in [
        ("Season 1/S01E01.mkv", json!([1399, 1, 1, "凛冬将至"])),
        ("Season 1/S01E02.mkv", json!([1399, 1, 2, "国王大道"])),
        ("Season 2/S02E01.mkv", json!([1399, 2, 1, "北境不忘"])),
    ] {
        let row = movie(&home, &format!("{SHOWS}/{show}/{file}"));
        assert_eq!(columns(&row, &EPISODE), expected);
    }
    folder(ANIME, "白箱");
    let row = movie(&home, &format!("{ANIME}/白箱/1.mkv"));
    assert_eq!(
        columns(&row, &["title", "scraper_source"]),
        json!(["白箱魔法使", "bangumi"])
    );
    folder(JAV, "SSIS-001");
    let row = movie(&home, &format!("{JAV}/SSIS-001/SSIS-001.mkv"));
    assert!(row["title"].as_str().unwrap().starts_with("SSIS-001 - "));
    assert_eq!(row["scraper_source"], "javdatabase");

    assert!(!home.logs().contains(TOKEN));
}

fn upload(home: &Installation, manifest: &Value, component: &[u8]) -> (u16, Value) {
    let mut package = ZipWriter::new(Cursor::new(Vec::new()));
    let manifest = manifest.to_string();
    for (name, data) in [
        ("plugin.json", manifest.as_bytes()),
        ("hello_scraper.wasm", component),
    ] {
        package
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        package.write_all(data).unwrap();
    }
    let package = package.finish().unwrap().into_inner();
    let head =
        "--edge\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.zip\"\r\n\r\n";
    let body = [head.as_bytes(), &package, b"\r\n--edge--\r\n"].concat();
    let kind = "multipart/form-data; boundary=edge";
    home.send("POST", "/api/scraper-plugins/install", kind, &body)
}

/// 设置页列表里的版本和是否启用。
fn installed(home: &Installation) -> Option<(Value, Value)> {
    let (_, answer) = home.get("/api/scraper-plugins");
    let mut rows = answer["items"].as_array().unwrap().iter();
    let row = rows.find(|row| row["name"] == "hello")?;
    Some((row["version"].clone(), row["enabled"].clone()))
}

fn can_choose(home: &Installation) -> bool {
    let (_, answer) = home.get("/api/scrapers");
    let mut items = answer["items"].as_array().unwrap().iter();
    items.any(|item| item["name"] == "hello")
}

// DIFF-120
#[test]
fn an_uploaded_plugin_scrapes_until_it_is_deleted() {
    let seed = Seed::default()
        .library(FILMS, "hello")
        .movie(FILMS, "你好", "a.mkv", &json!({}));
    let home = Installation::start(&seed);
    let source = repository().join("rust/plugins/examples/hello-scraper");
    let manifest = fs::read(source.join("plugin.json")).unwrap();
    let manifest: Value = serde_json::from_slice(&manifest).unwrap();
    let component = fs::read(component(&source)).unwrap();
    let files = home.data().join("plugins/hello");

    // 不能运行的插件装不上。
    let (status, answer) = upload(&home, &manifest, b"\0asm not a component");
    let detail = answer["detail"].as_str().unwrap();
    assert_eq!(status, 400, "{detail}");
    assert!(detail.starts_with("插件 hello 无效："), "{detail}");
    assert!(!files.exists());
    assert_eq!(installed(&home), None);

    let (status, answer) = upload(&home, &manifest, &component);
    assert_eq!(status, 200, "{answer}");
    assert_eq!(installed(&home), Some((json!("0.0.0"), json!(false))));
    assert!(!can_choose(&home));
    post(&home, "/api/scraper-plugins/hello/enable", &Value::Null);
    assert!(can_choose(&home));
    let film = format!("{FILMS}/你好/a.mkv");
    let answer = on_movie(&home, &film, "rescrape", &Value::Null);
    assert_eq!(answer["source"], "hello");
    assert_eq!(movie(&home, &film)["title"], "你好");

    // 更新失败时原来的版本继续可用。
    let mut update = manifest.clone();
    update["version"] = json!("0.1.0");
    assert_eq!(upload(&home, &update, b"\0asm not a component").0, 400);
    assert_eq!(installed(&home), Some((json!("0.0.0"), json!(true))));
    on_movie(&home, &film, "rescrape", &Value::Null);

    assert_eq!(upload(&home, &update, &component).0, 200);
    assert_eq!(installed(&home), Some((json!("0.1.0"), json!(false))));
    assert!(!files.join("0.0.0").exists());
    post(&home, "/api/scraper-plugins/hello/enable", &Value::Null);
    on_movie(&home, &film, "rescrape", &Value::Null);
    post(&home, "/api/scraper-plugins/hello/disable", &Value::Null);
    assert!(!can_choose(&home));

    let delete = || home.send("DELETE", "/api/scraper-plugins/hello", "text/plain", b"");
    assert_eq!(delete().0, 409);
    home.edit("UPDATE library_settings SET scraper='auto'");
    assert_eq!(delete(), (200, json!({ "ok": true })));
    assert_eq!(installed(&home), None);
    assert!(!files.exists());
}

// DIFF-140
/// 图片模块只在插件启用时从它声明的网站取图；启用之前，用户能看到是哪些网站。
#[test]
fn covers_from_an_uploaded_plugins_site_follow_its_switch() {
    let picture = "https://covers.example/a.png";
    let columns = json!({ "cover_remote": picture });
    let seed = Seed::default()
        .library(FILMS, "auto")
        .movie(FILMS, "你好", "a.mkv", &columns);
    let home = Installation::with_picture(&seed, picture);
    let film = movie(&home, &format!("{FILMS}/你好/a.mkv"));
    let cover = |home: &Installation| home.get(&format!("/api/cover/{}", film["id"])).0;
    home.until("the artwork module", |home| cover(home) == 404);

    let source = repository().join("rust/plugins/examples/hello-scraper");
    let manifest = fs::read(source.join("plugin.json")).unwrap();
    let mut manifest: Value = serde_json::from_slice(&manifest).unwrap();
    manifest["permissions"]["net"] = json!(["covers.example", "api.example.test"]);
    let component = fs::read(component(&source)).unwrap();
    let (status, answer) = upload(&home, &manifest, &component);
    assert_eq!(status, 200, "{answer}");
    let hosts = json!(["api.example.test", "covers.example"]);
    assert_eq!(answer["plugin"]["net_hosts"], hosts);
    let (_, listed) = home.get("/api/scraper-plugins");
    for row in listed["items"].as_array().unwrap() {
        let expected = (row["name"] == "hello").then_some(&hosts);
        assert_eq!(row.get("net_hosts"), expected, "{row}");
    }
    assert_eq!(cover(&home), 404);

    post(&home, "/api/scraper-plugins/hello/enable", &Value::Null);
    home.until("the cover", |home| cover(home) == 200);
    post(&home, "/api/scraper-plugins/hello/disable", &Value::Null);
    home.until("no cover", |home| cover(home) == 404);
    post(&home, "/api/scraper-plugins/hello/enable", &Value::Null);
    home.until("the cover again", |home| cover(home) == 200);
    let deleted = home.send("DELETE", "/api/scraper-plugins/hello", "text/plain", b"");
    assert_eq!(deleted.0, 200);
    home.until("no cover either", |home| cover(home) == 404);
}

/// Python 后端对同一批上游应答的结果。
#[test]
fn the_tmdb_reads_match_python() {
    let folder = "Anime/Movie [tmdbid=603]";
    let seed = Seed::default()
        .library(FILMS, "auto")
        .movie(FILMS, folder, "Movie.mkv", &json!({}));
    let home = Installation::start(&seed);
    let mut checked = 0;
    for file in ["normal", "boundary", "error"] {
        let corpus = repository().join(format!("fixtures/http-corpus/{file}.jsonl"));
        for line in fs::read_to_string(corpus).unwrap().lines() {
            let case: Value = serde_json::from_str(line).unwrap();
            let (request, response) = (&case["request"], &case["response"]);
            let path = request["path"].as_str().unwrap();
            let reads = [
                "/api/folder-backdrops",
                "/api/tmdb-",
                "/api/person",
                "/api/release-dates",
                "/api/season-images",
                "/api/episode-images",
            ];
            if !reads.iter().any(|read| path.starts_with(read)) {
                continue;
            }
            let query = request["query"].as_object().unwrap().iter();
            let query = query.map(|(name, value)| {
                let value = value.as_str().unwrap();
                let value = value.replace("fixtures/media", FILMS);
                format!("{name}={}", percent_encode(&value))
            });
            let query = query.collect::<Vec<_>>().join("&");
            let (status, answer) = home.get(&format!("{path}?{query}"));
            let expected = response["body"]["text"].as_str().unwrap();
            let expected: Value = serde_json::from_str(expected).unwrap();
            assert_eq!(status, response["status"], "{}", case["case_id"]);
            assert_eq!(answer, expected, "{}", case["case_id"]);
            checked += 1;
        }
    }
    assert_eq!(checked, 19);
}
