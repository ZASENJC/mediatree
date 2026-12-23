use std::collections::BTreeMap;
use std::fs;
use std::ops::ControlFlow;
use std::path::Path;
use std::time::{Duration, SystemTime};

use jiff::tz::TimeZone;
use mt_localmeta::{is_named_cover, DiskFs, MediaFs};
use serde_json::{json, Value};
use storage_api::args::UpsertItem;

use super::{golden_file, repo, text, touch};
use crate::listing::list_videos;
use crate::time::{folder_time, local_zone};
use crate::walk::{walk_library, Library};

fn scan(root: &str, scraper: &str) -> Vec<UpsertItem> {
    let library = Library {
        media_root: root.to_owned(),
        scraper: scraper.to_owned(),
    };
    let mut items = Vec::new();
    walk_library(&DiskFs, &library, &mut |item| {
        items.push(item);
        ControlFlow::Continue(())
    });
    items
}

fn fixture_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_836_800)
}

/// Copies the fixture library and gives its folders the time the goldens were made with.
fn copy_library(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_library(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
    fs::File::open(to)
        .unwrap()
        .set_modified(fixture_time())
        .unwrap();
}

/// Whether the walk now leaves out what Python only skipped next to a video (DIFF-047).
fn is_in_skipped_folder(path: &str) -> bool {
    path.split('/')
        .rev()
        .skip(1)
        .any(mt_localmeta::should_skip_dir)
}

/// The golden item with the fields the folder's NFO now fills in (DIFF-045).
fn apply_nfo(item: &mut Value) {
    let nfo = golden_file("parse_nfo.json")["results"][2]["expected_after_diff_045"].clone();
    item["title"] = nfo["title"].clone();
    item["release_date"] = nfo["premiered"].clone();
    item["duration"] = nfo["runtime"].clone();
    let baseline = item["local_metadata"].as_str().unwrap();
    let nfo_text = concat!(
        r#"{"nfo": {"nfo_type": "movie", "title": "The Matrix (Fixture)", "#,
        r#""original_title": "The Matrix", "plot": "A4 fixture NFO, not a real movie.", "#,
        r#""year": 1999, "premiered": "1999-03-31", "rating": 8.2, "runtime": 2, "#,
        r#""genre": "Action, Sci-Fi", "actors": ["Actor One", "Actor Two"], "#,
        r#""director": "Fixture Director", "studio": "Fixture Studio"}, "#,
    );
    item["local_metadata"] = baseline.replacen('{', nfo_text, 1).into();
}

/// Encoder names are no codes any more, so the title takes their place (DIFF-031).
fn replace_encoder_code(item: &mut Value) {
    if ["HEVC-10", "MA-10", "X2-64", "X2-65"].contains(&item["code"].as_str().unwrap()) {
        item["code"] = item["clean_title"].clone();
    }
}

/// `Show - 01` is episode 1 of `Show` now (DIFF-116).
fn recognize_dashed_episode(row: &mut Value) {
    let old = row["clean_title"].as_str().unwrap().to_owned();
    let Some((title, number)) = old.split_once(" - ") else {
        return;
    };
    let episode: i64 = number.parse().unwrap();
    for column in ["code", "title", "clean_title"] {
        if row[column] == old.as_str() {
            row[column] = title.into();
        }
    }
    row["display_title"] = format!("{title} - EP{number}").into();
    row["episode_number"] = episode.into();
    row["tmdb_type"] = "tv".into();
    row["tmdb_season"] = 1.into();
    row["tmdb_episode"] = episode.into();
    let naming = |title: &str, episode: &str, label: &str, display: &str| {
        format!(
            r#""clean_title": "{title}", "episode": {episode}, "episode_label": "{label}", "display_title": "{display}""#
        )
    };
    let label = format!("EP{number}");
    let display = format!("{title} - {label}");
    let metadata = row["local_metadata"].as_str().unwrap().replace(
        &naming(&old, "null", "", &old),
        &naming(title, &episode.to_string(), &label, &display),
    );
    row["local_metadata"] = metadata.into();
}

/// DIFF-134: the cover of a series goes before the still of an episode, and that is no cover
/// for the others.
fn replace_stills(row: &mut Value) {
    let video = row["path"].as_str().unwrap();
    let cover = row["cover_local"].as_str().unwrap_or("");
    if cover.ends_with("S01E01.still.jpg") {
        row["cover_local"] = "fixtures/media/Anime/葬送的芙莉莲/poster.jpg".into();
    } else if cover.ends_with("第一集.jpg") && !video.ends_with("第一集.mkv") {
        row["cover_local"] = Value::Null;
    } else if cover.ends_with("第一集.jpg") || !cover.is_empty() && !is_named_cover(cover, video)
    {
        row["other_cover"] = row["cover_local"].take();
    }
}

/// An absent key and `null` mean the same to `scan.upsert_movies`.
fn without_nulls(mut item: Value) -> Value {
    item.as_object_mut()
        .unwrap()
        .retain(|_, value| !value.is_null());
    item
}

/// Python went through folders in the order of the disk, which here is by name.
#[test]
fn the_walk_finds_what_python_found() {
    let media = repo().join("fixtures/media");
    let media = text(&media);
    let sorted = |names: Vec<&Value>| {
        let mut names: Vec<_> = names.iter().map(|name| name.as_str().unwrap()).collect();
        names.sort_unstable();
        names.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    let raw = golden_file("raw_readdir_order.json");
    for folder in raw["entries"].as_array().unwrap() {
        let names = ["dirnames", "filenames"].map(|key| folder[key].as_array().unwrap());
        let entries = DiskFs.read_dir(&format!("{media}/{}", folder["dir"].as_str().unwrap()));
        let mut found: Vec<_> = entries
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        found.sort_unstable();
        // An empty folder came later, and what makes Git keep it. The generator of the media
        // also leaves a file that Git ignores.
        found.retain(|name| ![".gitkeep", "空目录", ".DS_Store"].contains(&name.as_str()));
        assert_eq!(found, sorted(names.into_iter().flatten().collect()));
    }

    let walk = golden_file("walk_order.json");
    let mut expected = sorted(walk["item_order"].as_array().unwrap().iter().collect());
    expected.retain(|path| !is_in_skipped_folder(path));
    let found = list_videos(&DiskFs, media, &BTreeMap::new()).files;
    let found: Vec<_> = found
        .keys()
        .map(|path| path.replace(media, "fixtures/media"))
        .collect();
    assert_eq!(found, expected);
}

#[test]
fn the_fixture_library() {
    let temp = tempfile::tempdir().unwrap();
    copy_library(&repo().join("fixtures/media"), temp.path());
    let root = text(temp.path());
    let local_time = folder_time(fixture_time(), &local_zone()).unwrap();

    let mut expected = BTreeMap::new();
    for item in golden_file("scan_items.json")["items"].as_array().unwrap() {
        let mut item = item.clone();
        let present = item["present_keys"].clone();
        let path = item["path"].as_str().unwrap().to_owned();
        if is_in_skipped_folder(&path) {
            continue;
        }
        item.as_object_mut()
            .unwrap()
            .retain(|key, _| present.as_array().unwrap().contains(&json!(key)));
        if path.contains("The.Matrix.1999") {
            apply_nfo(&mut item);
        }
        replace_encoder_code(&mut item);
        recognize_dashed_episode(&mut item);
        replace_stills(&mut item);
        item["created_at"] = local_time.clone().into();
        let item = item.to_string().replace("fixtures/media", root);
        let item = without_nulls(serde_json::from_str(&item).unwrap());
        expected.insert(item["path"].as_str().unwrap().to_owned(), item);
    }
    assert_eq!(expected.len(), 22);

    let items = scan(root, "auto");
    assert!(items.is_sorted_by_key(|item| {
        let (folder, name) = item.path.rsplit_once('/').unwrap();
        (folder.split('/').collect::<Vec<_>>(), name)
    }));
    let items: BTreeMap<_, _> = items
        .into_iter()
        .map(|item| {
            (
                item.path.clone(),
                without_nulls(serde_json::to_value(item).unwrap()),
            )
        })
        .collect();
    assert_eq!(
        items.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>()
    );
    for (path, item) in &items {
        assert_eq!(item, &expected[path], "{path}");
    }
}

#[test]
fn specials_belong_to_the_folder_above() {
    let recorded = golden_file("special_roles.json");
    let temp = tempfile::tempdir().unwrap();
    copy_library(&repo().join("fixtures/media"), temp.path());
    let root = text(temp.path());
    let items = scan(root, "auto");
    // Folders called `sp` right below the library are not scanned at all.
    let is_in_root_sp = |item: &UpsertItem| item.path.starts_with(&format!("{root}/sp/"));
    assert!(temp.path().join("sp").is_dir() && !items.iter().any(is_in_root_sp));

    let (specials, main): (Vec<_>, Vec<_>) = items
        .into_iter()
        .partition(|item| item.content_role.as_deref() == Some("special"));
    // DIFF-047 leaves out videos in skipped folders, which were all main content.
    let skipped = golden_file("scan_items.json")["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| is_in_skipped_folder(item["path"].as_str().unwrap()))
        .count();
    assert_eq!(json!(main.len() + skipped), recorded["count_main"]);
    assert!(main.iter().all(|item| item.special_parent_levels.is_none()));

    let mut expected = recorded["specials"].as_array().unwrap().clone();
    assert_eq!(json!(specials.len()), recorded["count_special"]);
    for item in specials {
        let item = serde_json::to_value(item).unwrap();
        let path = item["path"]
            .as_str()
            .unwrap()
            .replace(root, "fixtures/media");
        let index = expected.iter().position(|row| row["path"] == path);
        let mut row = expected.remove(index.unwrap());
        row["path"] = item["path"].clone();
        for (key, value) in row.as_object().unwrap() {
            assert_eq!(
                item.get(key).unwrap_or(&Value::Null),
                value,
                "{path}: {key}"
            );
        }
    }
}

#[test]
fn awkward_layouts() {
    for case in golden_file("scan_edge_cases.json")["results"]
        .as_array()
        .unwrap()
    {
        let temp = tempfile::tempdir().unwrap();
        // The folder's name counts as a possible code, so it must not be random.
        let library = temp.path().join("library");
        fs::create_dir(&library).unwrap();
        for (name, kind) in case["entries"].as_object().unwrap() {
            if kind == "dir" {
                fs::create_dir_all(library.join(name)).unwrap();
            } else {
                touch(&library, name);
            }
        }
        let root = text(&library);
        let prefix = format!("{root}/");
        let mut items: Vec<_> = scan(root, "auto")
            .into_iter()
            .map(|item| {
                json!({
                    "clean_title": item.clean_title,
                    "code": item.code,
                    "content_role": item.content_role,
                    "folder_levels": item.folder_levels,
                    "relative_path": item.path.strip_prefix(&prefix),
                    "special_parent_levels": item.special_parent_levels,
                    "title": item.title,
                })
            })
            .collect();
        let path = |item: &Value| item["relative_path"].as_str().unwrap().to_owned();
        let mut expected = case["items"].as_array().unwrap().clone();
        expected.retain(|item| !is_in_skipped_folder(&path(item)));
        expected.sort_by_key(path);
        items.sort_by_key(path);
        assert_eq!(items, expected, "{}", case["name"]);
    }
}

#[test]
fn folder_times_are_local() {
    let file = golden_file("created_at_timezone.json");
    assert_eq!(file["folder_mtime_epoch"], 1_577_836_800);
    for probe in file["tz_probes"].as_array().unwrap() {
        let zone = TimeZone::posix(probe["posix_tz"].as_str().unwrap()).unwrap();
        let time = folder_time(fixture_time(), &zone);
        assert_eq!(json!(time), probe["localtime_rendering"], "{probe}");
    }
}

#[test]
fn folder_times_match_python_at_the_edges() {
    let zone = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
    // datetime.fromtimestamp(os.path.getmtime(path)) under the same TZ.
    for (seconds, nanos, expected) in [
        (1_711_846_799, 0, "2024-03-31 01:59:59"),
        (1_711_846_800, 0, "2024-03-31 03:00:00"),
        (1_729_990_799, 0, "2024-10-27 02:59:59"),
        (1_729_990_800, 0, "2024-10-27 02:00:00"),
        (1_700_000_000, 999_999_000, "2023-11-14 23:13:20"),
        (1_700_000_000, 999_999_999, "2023-11-14 23:13:21"),
        (0, 1, "1970-01-01 01:00:00"),
        (-1, 500_000_000, "1970-01-01 00:59:59"),
        (-1, 999_999_999, "1970-01-01 01:00:00"),
        (-1_009_000_000, 0, "1938-01-10 19:13:20"),
    ] {
        let time = match u64::try_from(seconds) {
            Ok(after) => SystemTime::UNIX_EPOCH + Duration::from_secs(after),
            Err(_) => SystemTime::UNIX_EPOCH - Duration::from_secs(i64::unsigned_abs(seconds)),
        };
        let time = folder_time(time + Duration::from_nanos(nanos), &zone);
        assert_eq!(time.as_deref(), Some(expected), "{seconds}.{nanos:09}");
    }
    assert_eq!(folder_time(SystemTime::UNIX_EPOCH, &zone), None);
}

#[test]
fn javdatabase_libraries_record_explicit_codes() {
    let temp = tempfile::tempdir().unwrap();
    touch(temp.path(), "ABP-123/movie.mkv");
    touch(temp.path(), "x264/movie.mkv");
    touch(temp.path(), "平凡/site.com@SNIS-001.mkv");
    let codes = |scraper| -> Vec<_> {
        scan(text(temp.path()), scraper)
            .into_iter()
            .map(|item| {
                let metadata = item.local_metadata.flatten().unwrap();
                let metadata: Value = serde_json::from_str(&metadata).unwrap();
                (item.code, metadata["jav_code_explicit"].as_bool())
            })
            .collect()
    };
    let code = |code: &str, explicit| (code.to_owned(), explicit);
    assert_eq!(
        codes("javdatabase"),
        [
            code("ABP-123", Some(true)),
            code("movie", Some(false)),
            code("SNIS-001", Some(true))
        ]
    );
    assert_eq!(
        codes("auto"),
        [
            code("ABP-123", None),
            code("movie", None),
            code("SNIS-001", None)
        ]
    );
}

// DIFF-093
#[test]
fn diff_116_seasons_and_half_episodes() {
    let temp = tempfile::tempdir().unwrap();
    for name in [
        "Show/[G] Show S2 - 03 (1080p) [F02B9CEE].mkv",
        "Show/[G] Show - 12.5 (1080p) [E1234567].mkv",
        "Show/Season 3/[G] Show S2 - 04 [1080p].mkv",
    ] {
        touch(temp.path(), name);
    }
    let items = scan(text(temp.path()), "auto");
    let columns = items.iter().map(|item| {
        assert_eq!(
            (item.code.as_str(), item.tmdb_type.as_deref()),
            ("Show", Some("tv"))
        );
        assert_eq!(item.episode_number, item.tmdb_episode);
        (
            item.tmdb_season,
            item.tmdb_episode,
            item.display_title.as_deref().unwrap(),
            item.episode_title.as_deref(),
        )
    });
    assert_eq!(
        columns.collect::<Vec<_>>(),
        [
            (Some(1), None, "Show - EP12.5", Some("EP12.5")),
            (Some(2), Some(3), "Show - EP03", None),
            // The folder counts first, as for every other episode.
            (Some(3), Some(4), "Show - EP04", None),
        ]
    );
}

#[test]
fn one_episode_nfo_does_not_name_the_whole_season() {
    let temp = tempfile::tempdir().unwrap();
    let nfo = "<episodedetails><title>Pilot</title><runtime>40</runtime></episodedetails>";
    for name in ["Show/S01E01.mkv", "Show/S01E02.mkv", "Film/Film.mkv"] {
        touch(temp.path(), name);
    }
    fs::write(temp.path().join("Show/S01E01.nfo"), nfo).unwrap();
    fs::write(temp.path().join("Film/Film.nfo"), nfo).unwrap();
    let found: Vec<_> = scan(text(temp.path()), "auto")
        .into_iter()
        .map(|item| (item.title, item.duration))
        .collect();
    assert_eq!(
        found,
        [
            (Some("Pilot".to_owned()), Some(40)),
            (None, None),
            (None, None)
        ]
    );
}

#[test]
fn links_are_not_followed_into_folders() {
    let temp = tempfile::tempdir().unwrap();
    touch(temp.path(), "A/a.mkv");
    let link = |target: &str, name: &str| {
        std::os::unix::fs::symlink(target, temp.path().join(name)).unwrap();
    };
    link("A", "B");
    link("..", "A/up");
    link("a.mkv", "A/b.mkv");
    link("missing.mkv", "A/c.mkv");
    let root = format!("{}//", text(temp.path()));
    let items = scan(&root, "auto");
    let paths: Vec<_> = items
        .iter()
        .map(|item| item.path.rsplit('/').next().unwrap())
        .collect();
    assert_eq!(paths, ["a.mkv", "b.mkv"]);
    assert!(items[0]
        .path
        .starts_with(&format!("{}/A/", text(temp.path()))));
    assert_eq!(items[0].media_root, root);
    assert!(scan("", "auto").is_empty());
}

#[test]
fn a_backslash_in_a_folder_name_separates_levels() {
    let temp = tempfile::tempdir().unwrap();
    touch(temp.path(), "Show\\S01/E01/a.mkv");
    touch(temp.path(), "Show\\SP/b.mkv");
    let items = scan(text(temp.path()), "auto");
    let found: Vec<_> = items
        .iter()
        .map(|item| {
            (
                item.folder_levels.as_deref().unwrap(),
                item.special_parent_levels.as_deref(),
            )
        })
        .collect();
    assert_eq!(found, [("Show/S01/E01", None), ("Show/SP", Some("Show"))]);
    assert!(items[0].path.ends_with("/Show\\S01/E01/a.mkv"));
}

#[test]
fn diff_122_films_sharing_a_folder_have_codes_and_covers_of_their_own() {
    let temp = tempfile::tempdir().unwrap();
    let files = [
        "ABP-123.mkv",
        "SNIS-001.mkv",
        "SNIS-001-poster.jpg",
        "poster.jpg",
        "mixed/Arrival (2016).jpg",
        "mixed/Arrival (2016).mkv",
        "mixed/Dune (2021).mkv",
        "mixed/SP/Trailer (2016).mkv",
        "mixed/SP/Trailer (2021).mkv",
        "mixed/folder.jpg",
        "movie/ABP-456.mkv",
        "movie/cover.jpg",
        "season/ABP-789.jpg",
        "season/Show - S01E01.mkv",
        "season/Show - S01E02.mkv",
    ];
    for name in files {
        touch(temp.path(), name);
    }
    let root = text(temp.path());
    let items = scan(root, "auto").into_iter().map(|item| {
        let relative = |path: &str| path[root.len() + 1..].to_owned();
        let named = item.cover_local.as_deref().map(relative);
        let other = item.other_cover.as_deref().map(relative);
        (relative(&item.path), item.code, named, other)
    });
    let items: Vec<_> = items.collect();
    let (poster, own, mixed) = (
        "SNIS-001-poster.jpg",
        "mixed/Arrival (2016).jpg",
        "mixed/folder.jpg",
    );
    let expected = [
        ("ABP-123.mkv", "ABP-123", None, None),
        ("SNIS-001.mkv", "SNIS-001", Some(poster), None),
        ("mixed/Arrival (2016).mkv", "Arrival", Some(own), None),
        ("mixed/Dune (2021).mkv", "Dune", None, None),
        (
            "mixed/SP/Trailer (2016).mkv",
            "Trailer (2016)",
            Some(mixed),
            None,
        ),
        (
            "mixed/SP/Trailer (2021).mkv",
            "Trailer (2021)",
            Some(mixed),
            None,
        ),
        (
            "movie/ABP-456.mkv",
            "ABP-456",
            Some("movie/cover.jpg"),
            None,
        ),
        (
            "season/Show - S01E01.mkv",
            "ABP-789",
            Some("poster.jpg"),
            None,
        ),
        (
            "season/Show - S01E02.mkv",
            "ABP-789",
            Some("poster.jpg"),
            None,
        ),
    ];
    let expected = expected.map(|(path, code, named, other)| {
        let [named, other] = [named, other].map(|cover| cover.map(str::to_owned));
        (path.to_owned(), code.to_owned(), named, other)
    });
    assert_eq!(items, expected);
}
