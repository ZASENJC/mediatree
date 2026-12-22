//! Setup, library settings and library passwords.

mod support;

use serde_json::{json, Value as Json};
use storaged::{ErrorCode, Service, ServiceConfig, Writer};
use support::{fails, rows, run, seed, service, Scratch};

fn settings(service: &Service, root: &str) -> Json {
    let sql = format!(
        "SELECT scraper, tmdb_key, password_hash, enabled FROM library_settings \
         WHERE media_root='{root}'"
    );
    rows(service, &sql).pop().unwrap_or(Json::Null)
}

fn password(service: &Service, table: &str) -> Option<String> {
    let found = rows(service, &format!("SELECT password_hash FROM {table}"));
    found.first()?[0].as_str().map(str::to_owned)
}

#[test]
fn setup_stores_every_library_and_hashes_passwords() {
    let scratch = Scratch::new("setup");
    let service = service(&scratch);
    let args = json!({ "libraries": [
        { "media_root": "/a", "scraper": "tmdb", "tmdb_key": "k1", "password": "libpass123" },
        { "media_root": "/b" },
    ]});
    let result = run(&service, "catalog.setup.save", args);
    let expected = json!({ "libraries": [
        { "media_root": "/a", "scraper": "tmdb_movie", "enabled": 1 },
        { "media_root": "/b", "scraper": "auto", "enabled": 1 },
    ]});
    assert_eq!(result, expected, "no key or hash in the answer");
    let hash = settings(&service, "/a")[2].as_str().unwrap().to_owned();
    assert!(mt_auth::verify_password("libpass123", &hash).valid);
    assert_eq!(settings(&service, "/b"), json!(["auto", "", null, 1]));
    assert_eq!(
        run(&service, "catalog.setup.save", json!({})),
        json!({ "libraries": [] })
    );
}

/// B08 and B01: one bad library stores none, and a token storaged cannot keep is refused
/// instead of being lost.
#[test]
fn setup_is_all_or_nothing() {
    let scratch = Scratch::new("setup-bad");
    let service = service(&scratch);
    let good = json!({ "media_root": "/a" });
    for bad in [
        json!({ "scraper": "auto" }),
        json!({ "media_root": "" }),
        json!({ "media_root": "/b", "password": 7 }),
    ] {
        let args = json!({ "libraries": [good, bad] });
        fails(
            &service,
            "catalog.setup.save",
            args,
            ErrorCode::InvalidArguments,
        );
    }
    let args = json!({ "libraries": [good], "tmdb_access_token": "secret-token" });
    let error = fails(
        &service,
        "catalog.setup.save",
        args,
        ErrorCode::InvalidArguments,
    );
    assert!(!error.to_string().contains("secret-token"));
    assert_eq!(settings(&service, "/a"), Json::Null);
}

#[test]
fn settings_replace_the_row_and_keep_null_apart_from_missing() {
    let scratch = Scratch::new("settings");
    let service = service(&scratch);
    let save = |args: Json| run(&service, "catalog.library_settings.save", args);
    let answer = save(
        json!({ "media_root": "/a", "scraper": " TMDB ", "tmdb_key": "k", "password_hash": "h", "enabled": 0 }),
    );
    assert_eq!(
        answer,
        json!({ "media_root": "/a", "scraper": "tmdb_movie" })
    );
    assert_eq!(settings(&service, "/a"), json!(["tmdb_movie", "k", "h", 0]));
    save(json!({ "media_root": "/a", "password_hash": "", "tmdb_key": null, "enabled": null }));
    assert_eq!(settings(&service, "/a"), json!(["auto", null, null, null]));
    save(json!({ "media_root": "/a" }));
    assert_eq!(settings(&service, "/a"), json!(["auto", "", null, 1]));
    for bad in [
        json!({ "media_root": "" }),
        json!({ "scraper": "auto" }),
        json!({ "media_root": "/a", "tmdb_key": ["x"] }),
    ] {
        fails(
            &service,
            "catalog.library_settings.save",
            bad,
            ErrorCode::InvalidArguments,
        );
    }
}

/// B04: a switched-off or hidden built-in scraper was still accepted.
#[test]
fn an_unavailable_scraper_falls_back_to_the_default() {
    let scratch = Scratch::new("scraper");
    let writer = Writer::open(scratch.join("browser.db"), scratch.path()).unwrap();
    let service = Service::new(writer, ServiceConfig::default()).unwrap();
    seed(
        &service,
        "INSERT INTO scraper_plugins (name, version, label, entrypoint, class_name, installed_path, enabled, builtin, deleted) \
         VALUES ('bangumi','1','b','p','P','x',0,1,0), ('javdatabase','1','j','p','P','x',1,1,1), \
                ('mine','1','m','p','P','x',1,0,0), ('off','1','o','p','P','x',0,0,0)",
    );
    let save = |service: &Service, scraper: &str| {
        let args = json!({ "media_root": "/a", "scraper": scraper });
        run(service, "catalog.library_settings.save", args)["scraper"].clone()
    };
    for (asked, stored) in [
        ("bangumi", "auto"),
        ("javdatabase", "auto"),
        ("off", "auto"),
        ("mine", "mine"),
        ("tmdb_tv", "tmdb_tv"),
    ] {
        assert_eq!(save(&service, asked), stored, "{asked}");
    }
    drop(service);
    let writer = Writer::open(scratch.join("browser.db"), scratch.path()).unwrap();
    let config = ServiceConfig {
        builtin_scrapers: false,
        ..ServiceConfig::default()
    };
    let service = Service::new(writer, config).unwrap();
    assert_eq!(save(&service, "auto"), "mine");
}

#[test]
fn a_library_password_is_hashed_and_an_empty_one_removes_it() {
    let scratch = Scratch::new("password");
    let service = service(&scratch);
    let set = |password: &str| {
        let args = json!({ "media_root": "/a", "password": password });
        run(&service, "catalog.library_passwords.set", args)
    };
    assert_eq!(set("libpass123"), json!({ "stored": true }));
    let hash = password(&service, "library_passwords").unwrap();
    assert!(mt_auth::verify_password("libpass123", &hash).valid);
    assert_eq!(set(""), json!({ "stored": false, "removed": 1 }));
    assert_eq!(password(&service, "library_passwords"), None);
}

/// B03: a number or a missing key removed the password, and a ready-made hash was stored.
#[test]
fn a_malformed_password_request_changes_nothing() {
    let scratch = Scratch::new("password-type");
    let service = service(&scratch);
    let args = json!({ "media_root": "/a", "password": "secret" });
    run(&service, "catalog.library_passwords.set", args);
    let before = password(&service, "library_passwords").unwrap();
    for bad in [
        json!({ "media_root": "/a", "password": 12345 }),
        json!({ "media_root": "/a", "password": ["x"] }),
        json!({ "media_root": "/a" }),
        json!({ "media_root": "/a", "password_hash": "md5:chosen" }),
        json!({ "media_root": "", "password": "x" }),
    ] {
        fails(
            &service,
            "catalog.library_passwords.set",
            bad,
            ErrorCode::InvalidArguments,
        );
    }
    assert_eq!(password(&service, "library_passwords"), Some(before));
    let args = json!({ "media_root": "/a", "password": "new", "password_hash": "md5:chosen" });
    run(&service, "catalog.library_passwords.set", args);
    let hash = password(&service, "library_passwords").unwrap();
    assert!(mt_auth::verify_password("new", &hash).valid);
}

#[test]
fn a_legacy_hash_is_upgraded_only_if_it_is_still_the_stored_one() {
    let scratch = Scratch::new("password-upgrade");
    let service = service(&scratch);
    seed(
        &service,
        "INSERT INTO library_passwords (media_root, password_hash) VALUES ('/a','old')",
    );
    let upgrade = |previous: &str| {
        let args = json!({ "media_root": "/a", "previous_hash": previous, "password_hash": "new" });
        run(&service, "catalog.library_passwords.upgrade", args)
    };
    assert_eq!(upgrade("changed meanwhile"), json!({ "updated": 0 }));
    assert_eq!(
        password(&service, "library_passwords").as_deref(),
        Some("old")
    );
    assert_eq!(upgrade("old"), json!({ "updated": 1 }));
    assert_eq!(
        password(&service, "library_passwords").as_deref(),
        Some("new")
    );
}
