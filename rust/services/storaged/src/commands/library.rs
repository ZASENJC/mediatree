//! Library settings and passwords (`database.py:1248-1313`, `:1443-1467`,
//! `main.py:236-257`).

use mt_store::queries::{valid_scraper, ScraperAvailability};
use rusqlite::Transaction;
use serde::Deserialize;
use serde_json::{json, Map, Value as Json};
use storage_api::args::{present, RegisterLibraries, UpgradeLibraryPassword};
use storage_api::{CommandName, Scope, StoragedError};

use super::json::{falsy, sql_value};
use super::{invalid, run, Context, Outcome};
use crate::error::{query_error, sqlite_error};

/// `catalog.setup.save` arguments.
#[derive(Clone, Deserialize)]
#[allow(missing_debug_implementations)] // It holds hashes and keys.
pub struct SetupSave {
    /// The libraries as the wizard sent them, passwords already hashed.
    #[serde(default)]
    pub libraries: Vec<Map<String, Json>>,
    /// The host owns `config.json`, so a token here would be lost silently.
    #[serde(default)]
    pub tmdb_access_token: Json,
}

/// `catalog.library_settings.save` arguments.
#[derive(Clone, Deserialize)]
#[allow(missing_debug_implementations)] // It holds a hash and a key.
pub struct SettingsSave {
    /// The library.
    pub media_root: String,
    /// The requested scraper; an unknown one becomes the default.
    #[serde(default)]
    pub scraper: Option<String>,
    /// Absent stores an empty string, `null` stores NULL.
    #[serde(default, deserialize_with = "present")]
    pub tmdb_key: Option<Option<Json>>,
    /// A legacy per-library hash passed through from the request.
    #[serde(default)]
    pub password_hash: Option<String>,
    /// Absent means enabled.
    #[serde(default, deserialize_with = "present")]
    pub enabled: Option<Option<Json>>,
}

/// `catalog.library_passwords.set` arguments after [`hash_passwords`].
#[derive(Deserialize)]
#[allow(missing_debug_implementations)] // It holds a hash.
pub struct PasswordSet {
    /// The library.
    pub media_root: String,
    /// `None` removes the password.
    pub password_hash: Option<String>,
}

/// Replaces plain passwords by their hashes, before the transaction opens: PBKDF2 is far
/// too slow to run under the write lock. A hash supplied by the caller is dropped.
///
/// # Errors
///
/// `invalid_arguments` when a password is present but not a string, so that a malformed
/// request can never remove an existing password.
pub fn hash_passwords(command: CommandName, args: &Json) -> Result<Json, StoragedError> {
    let mut args = args.clone();
    match (command, args.as_object_mut()) {
        (CommandName::CatalogLibraryPasswordsSet, Some(object)) => {
            if !object.contains_key("password") {
                return Err(invalid("`password` is required; an empty one removes it"));
            }
            hash_password(object)?;
        }
        (CommandName::CatalogSetupSave, Some(object)) => {
            let libraries = object.get_mut("libraries").and_then(Json::as_array_mut);
            for library in libraries.into_iter().flatten() {
                if let Some(library) = library.as_object_mut() {
                    hash_password(library)?;
                }
            }
        }
        _ => {}
    }
    Ok(args)
}

fn hash_password(object: &mut Map<String, Json>) -> Result<(), StoragedError> {
    let hash = match object.remove("password") {
        Some(Json::String(password)) if !password.is_empty() => {
            Json::String(mt_auth::hash_password(&password))
        }
        Some(value) if !falsy(&value) => return Err(invalid("`password` must be a string")),
        _ => Json::Null,
    };
    object.insert("password_hash".to_owned(), hash);
    Ok(())
}

/// `catalog.setup.save`: all libraries or none.
pub fn setup_save(
    tx: &Transaction<'_>,
    args: &SetupSave,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    if !falsy(&args.tmdb_access_token) {
        return Err(invalid(
            "`tmdb_access_token` is stored by the host, not by storaged",
        ));
    }
    let available = availability(tx, ctx)?;
    let mut stored = Vec::with_capacity(args.libraries.len());
    for (index, library) in args.libraries.iter().enumerate() {
        let settings = setup_library(index, library)?;
        let scraper = write_settings(tx, &settings, &available)?;
        stored.push(json!({
            "media_root": settings.media_root, "scraper": scraper, "enabled": 1,
        }));
    }
    let rows = stored.len() as u64;
    Ok(Outcome::new(json!({ "libraries": stored }), rows))
}

fn setup_library(index: usize, library: &Map<String, Json>) -> Result<SettingsSave, StoragedError> {
    let bad = |field: &str| invalid(format!("`libraries[{index}].{field}` is not valid"));
    let media_root = library
        .get("media_root")
        .and_then(Json::as_str)
        .filter(|root| !root.is_empty())
        .ok_or_else(|| bad("media_root"))?;
    let scraper = match library.get("scraper").filter(|value| !falsy(value)) {
        None => None,
        Some(Json::String(name)) => Some(name.clone()),
        Some(_) => return Err(bad("scraper")),
    };
    Ok(SettingsSave {
        media_root: media_root.to_owned(),
        scraper,
        tmdb_key: library.get("tmdb_key").map(|key| Some(key.clone())),
        password_hash: library
            .get("password_hash")
            .and_then(Json::as_str)
            .map(str::to_owned),
        enabled: None,
    })
}

/// `catalog.library_settings.save`.
pub fn settings_save(
    tx: &Transaction<'_>,
    args: &SettingsSave,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let scraper = write_settings(tx, args, &availability(tx, ctx)?)?;
    Ok(Outcome::new(
        json!({ "media_root": args.media_root, "scraper": scraper }),
        1,
    ))
}

fn availability(
    tx: &Transaction<'_>,
    ctx: Context<'_>,
) -> Result<ScraperAvailability, StoragedError> {
    ScraperAvailability::load(tx, ctx.builtin_scrapers).map_err(query_error)
}

/// `save_library_settings`: a full replacement, so an absent hash clears the stored one.
fn write_settings(
    tx: &Transaction<'_>,
    settings: &SettingsSave,
    available: &ScraperAvailability,
) -> Result<String, StoragedError> {
    let scraper = valid_scraper(settings.scraper.as_deref(), available);
    let value = |given: &Option<Option<Json>>, default: Json| match given {
        None => default,
        Some(value) => value.clone().unwrap_or(Json::Null),
    };
    run(
        tx,
        "INSERT OR REPLACE INTO library_settings \
         (media_root, scraper, tmdb_key, password_hash, enabled) VALUES (?,?,?,?,?)",
        rusqlite::params![
            settings.media_root,
            scraper,
            sql_value("tmdb_key", &value(&settings.tmdb_key, json!("")))?,
            settings
                .password_hash
                .as_deref()
                .filter(|hash| !hash.is_empty()),
            sql_value("enabled", &value(&settings.enabled, json!(1)))?,
        ],
    )?;
    Ok(scraper)
}

/// `scan.register_libraries` (`main.py:88-102`, `watcher.py:33-47`): gives a new media
/// root its default settings. Before the setup wizard ran there is nothing to add to.
pub fn register(
    tx: &Transaction<'_>,
    args: &RegisterLibraries,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    let known: Vec<String> = tx
        .prepare("SELECT media_root FROM library_settings")
        .and_then(|mut statement| {
            let rows = statement.query_map([], |row| row.get(0))?;
            rows.collect()
        })
        .map_err(sqlite_error)?;
    let same = |left: &str, right: &str| left.trim_end_matches('/') == right.trim_end_matches('/');
    let mut registered: Vec<&str> = Vec::new();
    if !known.is_empty() {
        let available = availability(tx, ctx)?;
        for root in &args.media_roots {
            Scope::library(root)?;
            let known = known.iter().map(String::as_str);
            if known
                .chain(registered.iter().copied())
                .any(|other| same(other, root))
            {
                continue;
            }
            let settings: SettingsSave = super::parse(
                CommandName::ScanRegisterLibraries,
                &json!({ "media_root": root }),
            )?;
            write_settings(tx, &settings, &available)?;
            registered.push(root);
        }
    }
    let rows = registered.len() as u64;
    Ok(Outcome::new(json!({ "registered": registered }), rows))
}

/// `catalog.library_passwords.set`.
pub fn password_set(
    tx: &Transaction<'_>,
    args: &PasswordSet,
    ctx: Context<'_>,
) -> Result<Outcome, StoragedError> {
    ctx.check_root(&args.media_root)?;
    let Some(hash) = &args.password_hash else {
        let removed = run(
            tx,
            "DELETE FROM library_passwords WHERE media_root=?",
            [&args.media_root],
        )?;
        return Ok(Outcome::new(
            json!({ "stored": false, "removed": removed }),
            removed,
        ));
    };
    run(
        tx,
        "INSERT OR REPLACE INTO library_passwords (media_root, password_hash) VALUES (?,?)",
        [&args.media_root, hash],
    )?;
    Ok(Outcome::new(json!({ "stored": true }), 1))
}

/// `catalog.library_passwords.upgrade`: `verify_library_password_v2` rewrites a legacy
/// hash in whichever of the two tables it verified against.
pub fn password_upgrade(
    tx: &Transaction<'_>,
    args: &UpgradeLibraryPassword,
) -> Result<Outcome, StoragedError> {
    if args.password_hash.is_empty() {
        return Err(invalid("`password_hash` is required"));
    }
    let mut updated = 0;
    for table in ["library_passwords", "library_settings"] {
        updated += run(
            tx,
            &format!("UPDATE {table} SET password_hash=? WHERE media_root=? AND password_hash=?"),
            [&args.password_hash, &args.media_root, &args.previous_hash],
        )?;
    }
    Ok(Outcome::updated(updated))
}
