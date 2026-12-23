//! `scan.upsert_movies` against `fixtures/golden/scan/upsert_semantics.json`, the frozen
//! Python's result for `database.upsert_movie`, column by column.

mod support;

use std::path::Path;

use serde::Deserialize;
use serde_json::json;
use storage_api::args::UpsertItem;
use storage_api::RowEffect;
use storaged::commands::scan::upsert_movie;
use storaged::Writer;
use support::Scratch;

/// The repo-relative golden path.
fn golden_path() -> std::path::PathBuf {
    // `CARGO_MANIFEST_DIR` is `rust/services/storaged`, so the repository root is
    // four levels up.
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../fixtures/golden/scan/upsert_semantics.json")
}

fn item_from(incoming: &serde_json::Value, path: &str) -> UpsertItem {
    let mut item = incoming.clone();
    item["path"] = path.into();
    if item["media_root"].is_null() {
        item["media_root"] = "".into();
    }
    if item["code"].is_null() {
        item["code"] = "".into();
    }
    UpsertItem::deserialize(item).expect("the golden input fits the command")
}

/// Inserts the golden's "existing" row, which includes columns `UpsertItem` does
/// not model (`overview`, `tmdb_id`, `cast`, `pending_review`, …).
/// Those are exactly the columns the special branch must NULL out, so they have to
/// be present before the upsert for the test to prove anything.
fn seed_existing(writer: &Writer, existing: &serde_json::Value, path: &str) -> Option<i64> {
    existing.as_object()?;
    let id = writer
        .immediate(|transaction| {
            // Build `(columns, values)` from the golden object, so a scenario can
            // name any column the frozen schema has.
            let mut columns = vec!["path".to_owned()];
            let mut values: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(path.to_owned())];
            for (key, value) in existing.as_object().expect("object") {
                columns.push(format!("\"{key}\""));
                values.push(match value {
                    serde_json::Value::Null => {
                        Box::new(Option::<String>::None) as Box<dyn rusqlite::ToSql>
                    }
                    serde_json::Value::Number(number) => {
                        if let Some(integer) = number.as_i64() {
                            Box::new(integer)
                        } else {
                            Box::new(number.as_f64().unwrap_or_default())
                        }
                    }
                    serde_json::Value::Bool(flag) => Box::new(i64::from(*flag)),
                    serde_json::Value::String(text) => Box::new(text.clone()),
                    other => Box::new(other.to_string()),
                });
            }
            let placeholders = vec!["?"; columns.len()].join(",");
            let sql = format!(
                "INSERT INTO movies ({}) VALUES ({placeholders})",
                columns.join(",")
            );
            let params: Vec<&dyn rusqlite::ToSql> =
                values.iter().map(|value| value.as_ref()).collect();
            transaction
                .execute(&sql, params.as_slice())
                .map_err(storaged::StoragedError::sqlite)?;
            Ok(transaction.last_insert_rowid())
        })
        .expect("seed existing row");
    Some(id)
}

/// Reads the 47 golden columns for `path` as JSON, `Null` for SQL NULL.
fn read_row(
    writer: &Writer,
    path: &str,
    columns: &[String],
) -> serde_json::Map<String, serde_json::Value> {
    writer
        .inspect(|conn| {
            let mut select = vec!["path".to_owned()];
            select.extend(columns.iter().map(|column| format!("\"{column}\"")));
            let sql = format!("SELECT {} FROM movies WHERE path=?", select.join(","));
            let mut statement = conn
                .prepare(&sql)
                .map_err(storaged::StoragedError::sqlite)?;
            let mut rows = statement
                .query([path])
                .map_err(storaged::StoragedError::sqlite)?;
            let Some(row) = rows.next().map_err(storaged::StoragedError::sqlite)? else {
                return Ok(serde_json::Map::new());
            };
            let mut record = serde_json::Map::new();
            for (index, column) in columns.iter().enumerate() {
                let value = match row
                    .get_ref(index + 1)
                    .map_err(storaged::StoragedError::sqlite)?
                {
                    rusqlite::types::ValueRef::Null => serde_json::Value::Null,
                    rusqlite::types::ValueRef::Integer(number) => serde_json::Value::from(number),
                    rusqlite::types::ValueRef::Real(number) => serde_json::Value::from(number),
                    rusqlite::types::ValueRef::Text(bytes) => {
                        serde_json::Value::from(String::from_utf8_lossy(bytes).into_owned())
                    }
                    rusqlite::types::ValueRef::Blob(bytes) => {
                        serde_json::Value::from(format!("<{} bytes>", bytes.len()))
                    }
                };
                record.insert(column.clone(), value);
            }
            Ok(record)
        })
        .expect("read row")
}

/// Every one of the 8 scenarios matches the frozen Python column for column.
#[test]
fn every_upsert_scenario_matches_the_b2_golden() {
    let path = golden_path();
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "cannot read the B2 golden at {}: {error}. It is generated by \
             `tools/golden/scan.py` and committed; a missing file means the fixtures \
             are not checked out.",
            path.display()
        )
    });
    let golden: serde_json::Value = serde_json::from_str(&text).expect("golden JSON");
    let columns: Vec<String> = golden["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect();
    assert!(
        columns.len() >= 45,
        "the golden should carry the full column set, got {}",
        columns.len()
    );

    let scenarios = golden["results"].as_array().expect("results");
    assert_eq!(scenarios.len(), 8, "B2 ships 8 upsert scenarios");

    let mut compared = 0usize;
    for scenario in scenarios {
        let name = scenario["name"].as_str().expect("name");
        let scratch = Scratch::new(&format!("upsert-{name}"));
        let writer = Writer::open(scratch.join("browser.db"), scratch.path()).expect("writer");
        let movie_path = format!("/media/upsert/{name}/movie.mkv");

        let existing_id = scenario
            .get("existing")
            .and_then(|existing| seed_existing(&writer, existing, &movie_path));
        // An "existing" of `null` in the golden means "insert", so `seed_existing`
        // returning `None` is the signal, not an empty object.
        let is_insert = scenario["existing"].is_null();
        assert_eq!(
            existing_id.is_none(),
            is_insert,
            "scenario `{name}` seeding"
        );

        let item = item_from(&scenario["incoming"], &movie_path);
        let (movie_id, _) = writer
            .immediate(|transaction| upsert_movie(transaction, &item))
            .unwrap_or_else(|error| panic!("scenario `{name}`: {error}"));

        // The returned id must match Python's `lastrowid` / lookup result, and an
        // existing row's id must be preserved (05-data-compat §1: a rescan must never
        // orphan `user_data`).
        let expected_id = scenario["returned_id"].as_i64().expect("returned_id");
        assert_eq!(movie_id, expected_id, "scenario `{name}`: returned id");
        if let Some(existing_id) = existing_id {
            assert_eq!(
                movie_id, existing_id,
                "scenario `{name}`: the id must be preserved across a rescan"
            );
        }

        // `row_count` catches a stray insert or delete.
        let row_count: i64 = writer
            .inspect(|conn| {
                conn.query_row("SELECT COUNT(*) FROM movies", [], |row| row.get(0))
                    .map_err(storaged::StoragedError::sqlite)
            })
            .expect("row count");
        assert_eq!(
            row_count,
            scenario["row_count"].as_i64().expect("row_count"),
            "scenario `{name}`: row count"
        );

        // Column-by-column. `updated_at` is not in the golden's column list (it is
        // non-deterministic), and `created_at` *is* — it is written by the separate
        // write-back, so a mistake there shows up as a diff.
        let actual = read_row(&writer, &movie_path, &columns);
        let expected = scenario["result_row"].as_object().expect("result_row");
        for column in &columns {
            let want = expected
                .get(column)
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let got = actual
                .get(column)
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            assert_eq!(
                got, want,
                "scenario `{name}`, column `{column}`: expected {want}, got {got}"
            );
            compared += 1;
        }
    }
    assert_eq!(compared, 8 * columns.len());
}

/// The `changed_columns` lists in the golden are reproduced exactly.
///
/// `changed_columns` is a derived view, but it is the one E4's checkpoint recovery
/// reads to decide whether a row actually moved, and it is the field a reviewer
/// skims. Comparing it separately means a diff names the *scenario* first, before
/// the column-by-column assertion fires.
#[test]
fn changed_columns_match_the_b2_golden() {
    let text = std::fs::read_to_string(golden_path()).expect("golden");
    let golden: serde_json::Value = serde_json::from_str(&text).expect("json");
    let columns: Vec<String> = golden["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect();

    for scenario in golden["results"].as_array().expect("results") {
        let name = scenario["name"].as_str().expect("name");
        let scratch = Scratch::new(&format!("changed-{name}"));
        let writer = Writer::open(scratch.join("browser.db"), scratch.path()).expect("writer");
        let movie_path = format!("/media/upsert/{name}/movie.mkv");
        let existing = &scenario["existing"];
        if !existing.is_null() {
            seed_existing(&writer, existing, &movie_path);
        }
        writer
            .immediate(|transaction| {
                upsert_movie(transaction, &item_from(&scenario["incoming"], &movie_path))
            })
            .expect("upsert");

        let actual = read_row(&writer, &movie_path, &columns);
        let mut changed: Vec<String> = Vec::new();
        for column in &columns {
            // `created_at` is excluded by the generator (`_upsert_scenario`
            // line 1505) because it is written by the separate write-back rather
            // than by the branch under test.
            if column == "created_at" {
                continue;
            }
            let before = existing
                .get(column)
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let after = actual
                .get(column)
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            // The golden's `_normalise` returns `None` for an absent key, which
            // serialises to `null`; a `null` in "existing" and an SQL NULL therefore
            // compare equal, exactly as `_normalise` does.
            if before != after {
                changed.push(column.clone());
            }
        }
        changed.sort();
        let expected: Vec<String> = scenario["changed_columns"]
            .as_array()
            .expect("changed_columns")
            .iter()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect();
        assert_eq!(changed, expected, "scenario `{name}`: changed_columns");
    }
}

#[test]
fn a_rescan_through_the_command_keeps_the_id_and_the_title() {
    let scratch = Scratch::new("upsert-command");
    let service = support::service(&scratch);
    let lease = support::acquire(&service, "/media/upsert", "scan@1");
    let upsert = |code: &str, title: serde_json::Value| {
        let item = json!({
            "path": "/media/upsert/command/movie.mkv", "media_root": "/media/upsert",
            "code": code, "title": title, "folder_levels": "command",
        });
        lease.run(&service, "scan.upsert_movies", json!({ "items": [item] }))
    };
    let first = upsert("CMD-001", json!("Command Title"));
    let second = upsert("CMD-002", json!(null));
    assert_eq!(first["effects"], json!([RowEffect::Inserted]));
    assert_eq!(second["effects"], json!([RowEffect::Updated]));
    assert_eq!(first["movie_ids"], second["movie_ids"]);
    assert_eq!(
        support::rows(&service, "SELECT code, title FROM movies"),
        [json!(["CMD-002", "Command Title"])]
    );
}

#[test]
fn diff_116_a_title_from_the_file_name_follows_it() {
    let scratch = Scratch::new("upsert-derived-title");
    let service = support::service(&scratch);
    let lease = support::acquire(&service, "/media/upsert", "scan@1");
    let upsert = |file: &str, name: &str| {
        let item = json!({
            "path": format!("/media/upsert/Show/{file}.mkv"), "media_root": "/media/upsert",
            "code": name, "title": name, "clean_title": name, "folder_levels": "Show",
        });
        lease.run(&service, "scan.upsert_movies", json!({ "items": [item] }));
    };
    let files = ["derived", "edited", "scraped"];
    for file in files {
        upsert(file, "Show - 01 F02B9CEE");
    }
    support::seed(
        &service,
        "UPDATE movies SET title='Mine' WHERE path LIKE '%/edited.mkv';
         UPDATE movies SET scraper_source='tmdb' WHERE path LIKE '%/scraped.mkv';",
    );
    for file in files {
        upsert(file, "Show");
    }
    assert_eq!(
        support::rows(
            &service,
            "SELECT title, clean_title FROM movies ORDER BY path"
        ),
        [
            json!(["Show", "Show"]),
            json!(["Mine", "Show"]),
            json!(["Show - 01 F02B9CEE", "Show"]),
        ]
    );
}

/// What the user has chosen, then a picture named like a cover, the scraped one, any other.
#[test]
fn diff_134_the_best_cover_stays() {
    let scratch = Scratch::new("upsert-covers");
    let service = support::service(&scratch);
    let lease = support::acquire(&service, "/media/upsert", "scan@1");
    let upsert = |covers: (Option<&str>, Option<&str>), role: &str| {
        let item = json!({
            "path": "/media/upsert/film.mkv", "media_root": "/media/upsert", "code": "film",
            "cover_local": covers.0, "other_cover": covers.1, "content_role": role,
        });
        lease.run(&service, "scan.upsert_movies", json!({ "items": [item] }));
        let sql = "SELECT cover_local, cover_remote FROM movies WHERE path LIKE '%/film.mkv'";
        support::rows(&service, sql).remove(0)
    };
    let (named, other) = ("/media/upsert/poster.jpg", "/media/upsert/still.jpg");
    let before = "/media/upsert/old.jpg";
    let address = "https://image.example/1.jpg";
    let scraped = "scraper_source='tmdb', tmdb_id=1, cover_remote";
    // What is stored, then the cover after a scan that finds nothing, a cover, another picture.
    let chosen = |key| [Some(key); 3];
    let cases = [
        ("cover_local='key'".to_owned(), chosen("key")),
        (format!("cover_local='key', {scraped}=NULL"), chosen("key")),
        (
            format!("cover_local='user-key', {scraped}='{address}'"),
            chosen("user-key"),
        ),
        (
            format!("cover_local='key', cover_remote='{address}'"),
            chosen("key"),
        ),
        (
            format!("cover_local='{before}', cover_remote='/media/upsert/b.jpg'"),
            chosen(before),
        ),
        (
            format!("cover_local='key', {scraped}='{address}'"),
            [Some("key"), Some(named), Some("key")],
        ),
        (
            format!("cover_local='{before}', {scraped}='{address}'"),
            [None, Some(named), None],
        ),
        (
            format!("cover_local=NULL, {scraped}='{address}'"),
            [None, Some(named), None],
        ),
        (
            format!("cover_local='{before}'"),
            [None, Some(named), Some(other)],
        ),
        (
            "cover_local='/media/upsert2/a.jpg'".to_owned(),
            [
                Some("/media/upsert2/a.jpg"),
                Some(named),
                Some("/media/upsert2/a.jpg"),
            ],
        ),
        (
            "cover_local=''".to_owned(),
            [None, Some(named), Some(other)],
        ),
    ];
    let pictures = [(None, None), (Some(named), None), (None, Some(other))];
    for (stored, expected) in cases {
        for (covers, expected) in pictures.into_iter().zip(expected) {
            upsert((None, None), "main");
            let store = format!("UPDATE movies SET {stored} WHERE path LIKE '%/film.mkv'");
            support::seed(&service, &store);
            let address = support::rows(&service, "SELECT cover_remote FROM movies").remove(0);
            let row = upsert(covers, "main");
            assert_eq!(row, json!([expected, address[0]]), "{stored} {covers:?}");
            assert_eq!(upsert(covers, "main"), row, "{stored} {covers:?} again");
            support::seed(&service, "DELETE FROM movies");
        }
    }
    for role in ["main", "special"] {
        for (covers, expected) in pictures.into_iter().zip([None, Some(named), Some(other)]) {
            assert_eq!(upsert(covers, role), json!([expected, null]), "new {role}");
            assert_eq!(upsert(covers, role), json!([expected, null]), "{role}");
            support::seed(&service, "DELETE FROM movies");
        }
    }
}
