//! `metadata.*` and `artwork.set_cover_local` against `fixtures/golden/metadata_merge`,
//! the frozen Python's effect on every column of every movie.
//!
//! Each step starts from Python's own state after the previous one, so a deviation shows
//! up in the step that causes it. The approved deviations are listed in [`expected`].

mod support;

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Map, Value as Json};
use storaged::Service;
use support::{acquire, run, Scratch};

type Table = BTreeMap<String, Map<String, Json>>;

/// Addresses Python managed to download while the golden was recorded.
const DOWNLOADED: [(&str, &str); 2] = [
    ("38mXOIoDceMzlcbuNClVnVYvSiY.jpg", "2d2bb6491d3ec997"),
    ("1IBItDBkaZ1Ldru3LsNUNuWgmVS.jpg", "5eae345ee6d95366"),
];
const EXTENDED: [&str; 6] = [
    "genre",
    "keywords",
    "studios",
    "tagline",
    "status",
    "content_rating",
];

struct Golden {
    _scratch: Scratch,
    service: Service,
    steps: Vec<Json>,
}

impl Golden {
    fn open(name: &str) -> Self {
        let file = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/golden/metadata_merge")
            .join(format!("{name}.json"));
        let golden: Json = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let scratch = Scratch::new(name);
        let service = support::service_on(&scratch, "db/golden.db");
        for row in golden["insert_into_movies"].as_array().unwrap() {
            write_row(&service, row.as_object().unwrap(), None);
        }
        Self {
            _scratch: scratch,
            service,
            steps: golden["steps"].as_array().unwrap().clone(),
        }
    }

    /// Runs each step and compares the whole table with what Python left behind.
    fn check(&self, name: &str) {
        for (index, step) in self.steps.iter().enumerate() {
            let before = table(&self.service);
            let python = after_python(&before, step);
            apply(&self.service, step, &python);
            compare(
                &format!("{name} step {index}"),
                &before,
                &table(&self.service),
                &expected(step, &before, &python),
            );
            for (path, row) in &python {
                write_row(&self.service, row, Some(path));
            }
        }
    }
}

fn write_row(service: &Service, row: &Map<String, Json>, path: Option<&str>) {
    let columns: Vec<String> = row.keys().map(|name| format!("\"{name}\"")).collect();
    let marks = vec!["?"; columns.len()].join(",");
    let columns = columns.join(",");
    let sql = match path {
        None => format!("INSERT INTO movies ({columns}) VALUES ({marks})"),
        Some(_) => format!("UPDATE movies SET ({columns}) = ({marks}) WHERE path=?"),
    };
    let mut values: Vec<rusqlite::types::Value> = row.values().map(sql_value).collect();
    values.extend(path.map(|path| path.to_owned().into()));
    service
        .writer()
        .inspect(|conn| {
            conn.execute(&sql, rusqlite::params_from_iter(values))
                .map_err(storaged::StoragedError::sqlite)
        })
        .unwrap();
}

fn sql_value(value: &Json) -> rusqlite::types::Value {
    match value {
        Json::Null => rusqlite::types::Value::Null,
        Json::String(text) => text.clone().into(),
        Json::Number(number) => match number.as_i64() {
            Some(integer) => integer.into(),
            None => number.as_f64().unwrap().into(),
        },
        other => panic!("not a cell: {other}"),
    }
}

fn table(service: &Service) -> Table {
    let names = support::rows(service, "SELECT name FROM pragma_table_info('movies')");
    let names: Vec<&str> = names.iter().map(|row| row[0].as_str().unwrap()).collect();
    support::rows(service, "SELECT * FROM movies")
        .into_iter()
        .map(|row| {
            let cells = names.iter().zip(row.as_array().unwrap());
            let row: Map<_, _> = cells
                .map(|(name, cell)| ((*name).to_owned(), cell.clone()))
                .collect();
            (row["path"].as_str().unwrap().to_owned(), row)
        })
        .collect()
}

fn after_python(before: &Table, step: &Json) -> Table {
    let mut after = before.clone();
    for (path, delta) in step["movies_delta_by_path"].as_object().unwrap() {
        let row = after.get_mut(path).unwrap();
        for (column, value) in delta.as_object().unwrap() {
            row.insert(column.clone(), value.clone());
        }
    }
    after
}

fn text<'a>(row: &'a Map<String, Json>, column: &str) -> &'a str {
    row[column].as_str().unwrap_or_default()
}

fn in_folder(row: &Map<String, Json>, root: &str, folder: &str) -> bool {
    let levels = text(row, "folder_levels");
    text(row, "media_root") == root
        && text(row, "content_role") != "special"
        && (levels == folder
            || levels
                .strip_prefix(folder)
                .is_some_and(|rest| rest.starts_with('/')))
}

/// Python's result with the approved deviations applied.
fn expected(step: &Json, before: &Table, python: &Table) -> Table {
    let mut expected = python.clone();
    let input = &step["input"];
    let root = input["media_root"].as_str().unwrap_or_default();
    match step["call"].as_str().unwrap() {
        "_apply_scraped_data" => {
            let folder = input["folder_levels"].as_str().unwrap();
            for (path, row) in &mut expected {
                // DIFF-073 literal folders, 074 no posters for sibling seasons, 079 no
                // write without a library.
                if root.is_empty() || !in_folder(row, root, folder) {
                    row.clone_from(&before[path]);
                    continue;
                }
                // DIFF-077 the ids of the source that was replaced.
                let old = text(&before[path], "scraper_source");
                if input["replace"] == json!(false)
                    && old == "tmdb"
                    && text(row, "scraper_source") == "bangumi"
                {
                    row["tmdb_id"] = Json::Null;
                }
                // DIFF-134 a cover that is there without a match is the user's.
                if input["replace"] == json!(false)
                    && old.is_empty()
                    && !text(&before[path], "cover_local").is_empty()
                {
                    for column in ["cover_local", "cover_remote"] {
                        row[column] = before[path][column].clone();
                    }
                }
            }
        }
        "clear_library_scraped_data" | "api_library_clear" | "api_save_library_setting" => {
            for row in expected.values_mut() {
                if text(row, "media_root") != root || text(row, "content_role") == "special" {
                    continue;
                }
                // DIFF-076 the six later columns, DIFF-062 the review queue.
                for column in EXTENDED {
                    row[column] = Json::Null;
                }
                if step["call"] == "api_save_library_setting" {
                    row["pending_review"] = json!(0);
                    row["review_candidates"] = Json::Null;
                }
            }
        }
        "_propagate_to_sibling_subfolders" => {
            for (path, row) in &mut expected {
                if python[path] == before[path] {
                    continue;
                }
                // DIFF-075 only what was copied, encoded once.
                let source = &before["/media/b3b/剧场/Season 1/E01.mkv"];
                for (column, value) in row.iter_mut() {
                    let copied = COPIED.contains(&column.as_str())
                        // The stored picture belonged to the replaced address.
                        || matches!(column.as_str(), "cover_local" | "updated_at");
                    if column == "cast" || column == "crew" {
                        *value = if source[column] == json!("[]") {
                            Json::Null
                        } else {
                            source[column].clone()
                        };
                    } else if !copied {
                        *value = before[path][column].clone();
                    }
                }
            }
        }
        _ => {}
    }
    expected
}

/// The columns `_propagate_to_sibling_subfolders` copies.
const COPIED: [&str; 13] = [
    "title",
    "original_title",
    "overview",
    "release_date",
    "cover_remote",
    "fanart_local",
    "tmdb_id",
    "tmdb_type",
    "scraper_source",
    "source_id",
    "bangumi_id",
    "cast",
    "crew",
];

fn apply(service: &Service, step: &Json, python: &Table) {
    let input = &step["input"];
    let root = input["media_root"].as_str().unwrap_or_default();
    match step["call"].as_str().unwrap() {
        "_apply_scraped_data" if root.is_empty() => {
            let args =
                json!({ "media_root": "", "folder_levels": input["folder_levels"], "fields": {} });
            let lease = acquire(service, "/media/b3b", "metadata@1");
            let refused = service.dispatch("metadata.apply_scraped", &lease.request(args));
            assert!(refused.is_err());
        }
        "_apply_scraped_data" => {
            let fields: Json =
                serde_json::from_str(input["fields_json"].as_str().unwrap()).unwrap();
            let args = json!({
                "media_root": root, "folder_levels": input["folder_levels"],
                "fields": fields, "replace": input["replace"],
            });
            let lease = acquire(service, root, "metadata@1");
            let done = lease.run(service, "metadata.apply_scraped", args);
            let folder = input["folder_levels"].as_str().unwrap();
            let targets = python
                .values()
                .filter(|row| in_folder(row, root, folder))
                .count();
            assert_eq!(done["updated"], json!(targets));
            deliver_cover(service, root, &fields, &done);
        }
        "clear_library_scraped_data" | "api_library_clear" => {
            clear(service, root, "explicit_clear")
        }
        "api_save_library_setting" => clear(service, root, "scraper_disabled"),
        "match_episodes_in_folder" => match_episodes(service, input, python),
        "_propagate_to_sibling_subfolders" => copy_to_siblings(service, root),
        other => panic!("no command for `{other}`"),
    }
}

/// The artwork module downloads after the commit and reports the key (DIFF-008).
fn deliver_cover(service: &Service, root: &str, fields: &Json, done: &Json) {
    let url = fields["cover_remote"].as_str().unwrap_or_default();
    let Some((_, key)) = DOWNLOADED.iter().find(|(name, _)| url.ends_with(name)) else {
        return;
    };
    let args = json!({
        "media_root": root, "movie_ids": done["movie_ids"], "cover_remote": url, "cover_local": key,
    });
    run(service, "artwork.set_cover_local", args);
}

fn clear(service: &Service, root: &str, reason: &str) {
    let lease = acquire(service, root, "metadata@1");
    let args = json!({ "media_root": root, "reason": reason });
    lease.run(service, "metadata.clear_scraped", args);
}

/// Sends the episode values Python found; which columns they may change is what the
/// comparison checks.
fn match_episodes(service: &Service, input: &Json, python: &Table) {
    let root = input["media_root"].as_str().unwrap();
    let folder = input["folder_levels"].as_str().unwrap();
    let before = table(service);
    let mut episodes = Vec::new();
    for (path, row) in python {
        if !in_folder(row, root, folder) || *row == before[path] {
            continue;
        }
        episodes.push(json!({
            "movie_id": row["id"],
            "core": {
                "tmdb_id": row["tmdb_id"], "tmdb_season": row["tmdb_season"],
                "tmdb_episode": row["tmdb_episode"], "episode_title": row["episode_title"],
                "episode_overview": row["episode_overview"], "episode_still": row["episode_still"],
                "episode_still_local": row["episode_still_local"],
            },
            "credits": { "cast": row["cast"].as_str().unwrap_or("[]"), "crew": row["crew"].as_str().unwrap_or("[]") },
        }));
    }
    let wanted = episodes.len();
    let lease = acquire(service, root, "metadata@1");
    let args = json!({ "media_root": root, "folder_levels": folder, "episodes": episodes });
    let done = lease.run(service, "metadata.match_episodes", args);
    assert_eq!(done, json!({ "updated": wanted }));
}

fn copy_to_siblings(service: &Service, root: &str) {
    let source = table(service)["/media/b3b/剧场/Season 1/E01.mkv"].clone();
    let mut fields = Map::new();
    for column in COPIED {
        fields.insert(column.to_owned(), source[column].clone());
    }
    let lease = acquire(service, root, "metadata@1");
    let args = json!({
        "media_root": root, "folder_levels": "剧场/Season 2", "fields": fields,
        "replace": true, "provided_only": true,
    });
    lease.run(service, "metadata.apply_scraped", args);
}

fn compare(step: &str, before: &Table, actual: &Table, expected: &Table) {
    for (path, row) in expected {
        for (column, want) in row {
            let got = &actual[path][column];
            if column == "updated_at" {
                let touched = |value: &Json| *value != before[path][column];
                assert_eq!(touched(got), touched(want), "{step}: {path} updated_at");
            } else {
                assert_eq!(got, want, "{step}: {path} {column}");
            }
        }
    }
}

fn check(name: &str) {
    Golden::open(name).check(name);
}

#[test]
fn field_merging_matches_python() {
    check("fields");
}

#[test]
fn covers_match_python() {
    check("artwork");
    check("artwork_delivery");
}

#[test]
fn folder_scope_matches_python() {
    check("scope");
}

#[test]
fn clearing_matches_python() {
    check("clear");
}

#[test]
fn episode_writes_match_python() {
    for name in [
        "episodes",
        "episode_edges",
        "episode_offset",
        "credit_shapes",
    ] {
        check(name);
    }
}

#[test]
fn copying_to_sibling_folders_matches_python() {
    check("siblings");
}
