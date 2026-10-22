//! The fourteen `catalog` write commands (task card D3b).
//!
//! [`crate::commands`] holds the bodies D3 landed first (`scan.upsert_movies`,
//! `scan.cleanup_missing`, `catalog.tags.*`, `user_state.save_progress_with_watched`).
//! This module holds the other fourteen entries of `03-contracts.md` §4.2's catalog
//! row, which E1b implemented on the module side and could not land here
//! (`docs/rust-refactor/lanes/E/E1b.md` §5). Every function is a transcription of one
//! frozen Python function; the doc comment on each one is its line range.
//!
//! | command | Python source |
//! |---|---|
//! | [`setup_save`] | `main.py:238-260` + `database.py:1303-1313` |
//! | [`library_settings_save`] | `database.py:1303-1313` (`save_library_settings`) |
//! | [`library_passwords_set`] | `database.py:1248-1259` (`set_library_password`) |
//! | [`folder_edit`] | `scanner.py:1743-1758` (`edit_folder_movies`), **DIFF-030** |
//! | [`folder_delete`] | `scanner.py:1761-1773` (`delete_folder_movies`), fenced |
//! | [`folder_set_watched`] | `database.py:1176-1213` (`set_folder_tag`) |
//! | [`folder_specials_set`] | `database.py:1009-1020` (`set_folder_specials_visibility`) |
//! | [`movie_edit`] | `main.py:741-762` |
//! | [`movie_delete`] | `database.py:1216-1219` (`delete_movie`) |
//! | [`categories_create`] / [`categories_update`] | `database.py:1141-1153` (`save_category`) |
//! | [`categories_delete`] | `database.py:1155-1158` (`delete_category`) |
//! | [`review_approve`] | `database.py:1503-1510` (`approve_review_item`), **DIFF-019** |
//! | [`review_clear`] | `database.py:1513-1517` (`clear_review_queue`), **DIFF-019** |
//!
//! # DIFF-019 / DIFF-030 are applied here, and only here
//!
//! Both registry entries approve adding `COALESCE(content_role, 'main') != 'special'`
//! to statements Python wrote without it. E1b's module sends `include_specials`; this
//! module is the half that **executes** the filter. The flag is opt-out, not opt-in,
//! for every command whose Python counterpart lacked the predicate, so a caller that
//! forgets it gets the fixed behaviour rather than the bug:
//!
//! | command | absent flag means | why |
//! |---|---|---|
//! | `catalog.folder.edit` | `false` (filter) | DIFF-030: the bug is the whole point of the entry |
//! | `catalog.review.clear` | `false` (filter) | DIFF-019: Python's `UPDATE` has no `WHERE` |
//! | `catalog.review.approve` | `false` (filter) | DIFF-019: same policy, same flag |
//! | `catalog.folder.set_watched` | `false` (filter) | Python already filters (`database.py:1185`) |
//! | `catalog.folder.delete` | **`true` (no filter)** | DIFF-030's documented exception: the user asked to delete the directory |
//!
//! # `user_data` is deliberately left alone
//!
//! Neither `delete_movie` nor `delete_folder_movies` touches `user_data`
//! (`database.py:1216-1219`, `scanner.py:1761-1773`), and `tags` disappears only
//! because of the `ON DELETE CASCADE` foreign key that Python's connection also has
//! enabled (`database.py:79`). `user_data.item_id` has **no** foreign key, so a deleted
//! movie leaves its watch progress, favourite flag and watched flag orphaned. There is
//! no approved DIFF for cascading it, and `05-data-compat.md` §1 forbids changing the
//! schema — so the orphan is reproduced on purpose. `tests/catalog_commands.rs`
//! asserts both halves: `tags` gone, `user_data` still there.
//!
//! # Why `LIKE` escaping is not uniform
//!
//! `set_folder_tag` escapes the folder name and adds `ESCAPE '\'`
//! (`database.py:1181-1212`), while `edit_folder_movies` and `delete_folder_movies`
//! build `f"{folder_levels}/%"` with no escaping and no `ESCAPE` clause
//! (`scanner.py:1746,1766`). That asymmetry is observable for a folder whose name
//! contains `%` or `_` — the B6 golden has `Pct` / `Under` rows for exactly that — so
//! the three statements keep their own spelling instead of sharing a helper.

use mt_store::pyjson::{py_json_dumps, Value as PyValue};
use mt_store::queries::ScraperAvailability;
use rusqlite::types::Value as SqlValue;
use rusqlite::Transaction;
use serde_json::Value as Json;
use storage_api::{CommandName, ErrorCode, StoragedError};

use crate::error::sqlite_error;

/// The DIFF-019 / DIFF-030 predicate, as an SQL fragment.
///
/// `COALESCE(content_role, 'main')` rather than `content_role != 'special'`: a NULL
/// role is a main row (`database.py:13`), and `NULL != 'special'` is NULL, which would
/// silently drop every legacy row from the result set.
pub const MAIN_ONLY: &str = " AND COALESCE(content_role, 'main') != 'special'";

/// What one command did: its result payload and the row count for `CmdResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogOutcome {
    /// The command's own result, as the module will read it.
    pub result: Json,
    /// Rows touched, when the command can count them cheaply.
    pub rows: Option<u64>,
}

impl CatalogOutcome {
    /// A result with a row count.
    #[must_use]
    pub fn counted(result: Json, rows: u64) -> Self {
        Self {
            result,
            rows: Some(rows),
        }
    }

    /// A result with no row count.
    #[must_use]
    pub fn bare(result: Json) -> Self {
        Self { result, rows: None }
    }
}

/// Replaces the clear-text passwords in `args` with the hashes that get stored.
///
/// Runs **before** the transaction opens, in [`crate::service::Service::dispatch`],
/// because 100 000 PBKDF2 iterations are long work and `03 §4`'s rule for this crate is
/// that the write transaction stays short (DIFF-008 bans the network and processes for
/// the same reason). The stored format is `mt-auth`'s, so it is
/// `pbkdf2:<salt16B hex>:<key32B hex>` (`05-data-compat.md` §2) and not something this
/// module re-derives.
///
/// Two commands carry a password:
///
/// * `catalog.library_passwords.set {media_root, password}` — `""` means "delete the
///   row" (`database.py:1252-1259`), so an empty password becomes `password_hash: null`.
/// * `catalog.setup.save {libraries: [{…, password}]}` — the same rule per library
///   (`main.py:246-248`: `if item.get("password")`).
///
/// Any other command is returned unchanged, so the caller can call this unconditionally.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] when `args` is not an object or `libraries` is not an
/// array.
pub fn hash_passwords(command: CommandName, args: &Json) -> Result<Json, StoragedError> {
    match command {
        CommandName::CatalogLibraryPasswordsSet => {
            let mut object = args.as_object().cloned().ok_or_else(|| {
                StoragedError::new(
                    ErrorCode::InvalidArguments,
                    "catalog.library_passwords.set: arguments must be an object",
                )
            })?;
            let password = object
                .remove("password")
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            object.insert(
                "password_hash".to_owned(),
                match password.is_empty() {
                    true => Json::Null,
                    false => Json::String(mt_auth::hash_password(&password)),
                },
            );
            Ok(Json::Object(object))
        }
        CommandName::CatalogSetupSave => {
            let mut object = args.as_object().cloned().ok_or_else(|| {
                StoragedError::new(
                    ErrorCode::InvalidArguments,
                    "catalog.setup.save: arguments must be an object",
                )
            })?;
            let Some(Json::Array(libraries)) = object.get("libraries").cloned() else {
                // Absent means "no libraries" (`data.get("libraries", [])`); a non-array
                // is a caller bug the body reports with the same code.
                return Ok(Json::Object(object));
            };
            let mut hashed = Vec::with_capacity(libraries.len());
            for entry in libraries {
                let mut library = match entry {
                    Json::Object(map) => map,
                    other => {
                        hashed.push(other);
                        continue;
                    }
                };
                if let Some(password) = library
                    .remove("password")
                    .and_then(|value| value.as_str().map(str::to_owned))
                {
                    library.insert(
                        "password_hash".to_owned(),
                        match password.is_empty() {
                            true => Json::Null,
                            false => Json::String(mt_auth::hash_password(&password)),
                        },
                    );
                }
                hashed.push(Json::Object(library));
            }
            object.insert("libraries".to_owned(), Json::Array(hashed));
            Ok(Json::Object(object))
        }
        _ => Ok(args.clone()),
    }
}

/// One `catalog.setup.save` library entry, as `api_setup_save` reads it.
///
/// The password is already hashed by [`hash_passwords`], which runs before the
/// transaction: 100 000 PBKDF2 iterations must not happen while the write lock is held.
/// Python hashed before it executed the statement too (`main.py:246-248`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupLibrary {
    /// `media_root` (required in Python: `item["media_root"]`).
    pub media_root: String,
    /// `item.get("scraper") or "auto"`.
    pub scraper: String,
    /// `item.get("tmdb_key", "")`.
    pub tmdb_key: String,
    /// `_hash_password(item["password"])` when truthy, else `None`.
    pub password_hash: Option<String>,
}

impl SetupLibrary {
    /// Parses one entry of `libraries`.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::InvalidArguments`] when the entry is not an object, has no
    /// non-empty string `media_root`, or has a non-string `scraper` / `tmdb_key`.
    pub fn parse(index: usize, entry: &Json) -> Result<Self, StoragedError> {
        let object = entry.as_object().ok_or_else(|| {
            StoragedError::new(
                ErrorCode::InvalidArguments,
                format!("catalog.setup.save: `libraries[{index}]` must be an object"),
            )
        })?;
        let media_root = object
            .get("media_root")
            .and_then(Json::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                StoragedError::new(
                    ErrorCode::InvalidArguments,
                    format!("catalog.setup.save: `libraries[{index}].media_root` is required"),
                )
            })?;
        // `item.get("scraper") or "auto"` — Python truthiness, so `null`, `""`, `false`
        // and `0` all mean "auto".
        let scraper = match object.get("scraper") {
            None => "auto".to_owned(),
            Some(value) if python_falsy(value) => "auto".to_owned(),
            Some(Json::String(text)) => text.clone(),
            Some(other) => {
                return Err(StoragedError::new(
                    ErrorCode::InvalidArguments,
                    format!(
                        "catalog.setup.save: `libraries[{index}].scraper` must be a string, got {other}"
                    ),
                ))
            }
        };
        let tmdb_key = optional_text(object.get("tmdb_key"), "tmdb_key")?;
        // Already hashed by `hash_passwords`; `null` and the empty string both mean
        // "no password", which `save_library_settings` stores as SQL `NULL`.
        let password_hash = object
            .get("password_hash")
            .and_then(Json::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        Ok(Self {
            media_root: media_root.to_owned(),
            scraper,
            tmdb_key,
            password_hash,
        })
    }
}

/// `POST /api/setup/save` (`main.py:238-260`).
///
/// Python sets the TMDB token in-process and then runs one `save_library_settings` per
/// library with `scraper=item.get("scraper") or "auto"`, `tmdb_key=item.get("tmdb_key","")`,
/// `password_hash=_hash_password(item["password"])` when a password is present and
/// `enabled=1`. The token itself is **not** stored here: `config.json` belongs to the
/// host (`05-data-compat.md` §3), and E1b publishes `setup.completed` for the scan.
///
/// The password hash never leaves this layer, not even as `result`: E1b puts the array
/// into the `setup.completed` event payload, which other modules read.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`] from the per-library writes.
pub fn setup_save(
    transaction: &Transaction<'_>,
    libraries: &[SetupLibrary],
    scraper_availability: &ScraperAvailability,
) -> Result<CatalogOutcome, StoragedError> {
    let mut stored = Vec::with_capacity(libraries.len());
    for library in libraries {
        let applied = write_library_settings(
            transaction,
            &library.media_root,
            Some(library.scraper.as_str()),
            &Json::String(library.tmdb_key.clone()),
            library.password_hash.clone(),
            // `enabled: 1` is a literal in `main.py:255`, not a request field.
            &Json::Number(1.into()),
            scraper_availability,
        )?;
        stored.push(serde_json::json!({
            "media_root": applied.media_root,
            "scraper": applied.scraper,
            "tmdb_key": applied.tmdb_key,
            "enabled": applied.enabled,
        }));
    }
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "libraries": stored }),
        libraries.len() as u64,
    ))
}

/// `POST /api/library-settings` (`database.py:1303-1313`).
///
/// `INSERT OR REPLACE` of the five columns. `scraper` goes through `_valid_scraper`,
/// which is `mt-store`'s transcription of `database.py:99-106`; the availability facts
/// come from [`scraper_availability`]. `password_hash` is `NULL` for Python's
/// `data.get("password_hash") or None`, and `enabled` keeps the request's value (the
/// route defaults it to `1`).
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] for a missing `media_root`, or [`ErrorCode::Sqlite`].
pub fn library_settings_save(
    transaction: &Transaction<'_>,
    args: &LibrarySettingsArgs,
    scraper_availability: &ScraperAvailability,
) -> Result<CatalogOutcome, StoragedError> {
    if args.media_root.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.library_settings.save: `media_root` is required",
        ));
    }
    let applied = write_library_settings(
        transaction,
        &args.media_root,
        args.scraper.as_deref(),
        &args.tmdb_key,
        args.password_hash.clone(),
        &args.enabled,
        scraper_availability,
    )?;
    Ok(CatalogOutcome::bare(serde_json::json!({
        "media_root": applied.media_root,
        "scraper": applied.scraper,
    })))
}

/// The arguments of `catalog.library_settings.save`, already type-checked.
#[derive(Debug, Clone, PartialEq)]
pub struct LibrarySettingsArgs {
    /// `media_root` (required).
    pub media_root: String,
    /// The raw `scraper`, normalised by `_valid_scraper` inside [`write_library_settings`].
    pub scraper: Option<String>,
    /// `tmdb_key` as the request carried it: `""` when the key was **absent**
    /// (`data.get("tmdb_key", "")`), and bound as-is when it was present — so an
    /// explicit `null` stores SQL `NULL`, which is what Python's `sqlite3` binds.
    pub tmdb_key: Json,
    /// An already-hashed password, or `None` for SQL `NULL`
    /// (`data.get("password_hash") or None`).
    pub password_hash: Option<String>,
    /// `enabled` as the request carried it: `1` when the key was **absent**
    /// (`data.get("enabled", 1)`), otherwise bound as-is, so an explicit `null`
    /// stores SQL `NULL` and a string stores text — exactly as Python binds it.
    pub enabled: Json,
}

/// What one `library_settings` write stored, after normalisation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedLibrarySettings {
    /// The media root.
    pub media_root: String,
    /// The normalised scraper name.
    pub scraper: String,
    /// The TMDB key as bound.
    pub tmdb_key: Json,
    /// The `enabled` value as bound.
    pub enabled: Json,
}

/// The one statement `save_library_settings` runs, shared by both callers.
fn write_library_settings(
    transaction: &Transaction<'_>,
    media_root: &str,
    scraper: Option<&str>,
    tmdb_key: &Json,
    password_hash: Option<String>,
    enabled: &Json,
    availability: &ScraperAvailability,
) -> Result<AppliedLibrarySettings, StoragedError> {
    let scraper = mt_store::queries::valid_scraper(scraper, availability);
    // `tmdb_key` and `enabled` are bound through `sql_value` rather than typed, because
    // Python passes whatever the dict held: `data.get("tmdb_key", "")` only defaults an
    // **absent** key, and `data.get("enabled", 1)` likewise. An explicit `null` therefore
    // stores SQL `NULL` in both columns — verified against Python 3.11's `sqlite3`, which
    // binds `None` as `NULL` and leaves the column's DEFAULT unapplied.
    transaction
        .execute(
            "INSERT OR REPLACE INTO library_settings \
             (media_root, scraper, tmdb_key, password_hash, enabled) \
             VALUES (?,?,?,?,?)",
            rusqlite::params![
                media_root,
                scraper,
                sql_value(tmdb_key),
                password_hash,
                sql_value(enabled)
            ],
        )
        .map_err(sqlite_error)?;
    Ok(AppliedLibrarySettings {
        media_root: media_root.to_owned(),
        scraper,
        tmdb_key: tmdb_key.clone(),
        enabled: enabled.clone(),
    })
}

/// `POST /api/library-passwords` (`database.py:1248-1259`).
///
/// A non-empty password stores the hash it is given; an **empty** one deletes the row.
/// That asymmetry is the route's "clear the password" path, so it is a success on both
/// branches — the result reports which one happened.
///
/// The hash arrives already computed: [`crate::commands`] has no clock or entropy
/// rules of its own, and more importantly the 100 000 PBKDF2 iterations must not run
/// while the write lock is held (the same "no long work inside a transaction" rule
/// DIFF-008 enforces for the network). [`crate::service`] hashes before it opens the
/// transaction.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] for an empty `media_root`, or [`ErrorCode::Sqlite`].
pub fn library_passwords_set(
    transaction: &Transaction<'_>,
    media_root: &str,
    password_hash: Option<&str>,
) -> Result<CatalogOutcome, StoragedError> {
    if media_root.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.library_passwords.set: `media_root` is required",
        ));
    }
    match password_hash {
        None => {
            let removed = transaction
                .execute(
                    "DELETE FROM library_passwords WHERE media_root=?",
                    [media_root],
                )
                .map_err(sqlite_error)? as u64;
            Ok(CatalogOutcome::counted(
                serde_json::json!({ "stored": false, "removed": removed }),
                removed,
            ))
        }
        Some(hash) => {
            transaction
                .execute(
                    "INSERT OR REPLACE INTO library_passwords (media_root, password_hash) VALUES (?,?)",
                    rusqlite::params![media_root, hash],
                )
                .map_err(sqlite_error)?;
            Ok(CatalogOutcome::counted(
                serde_json::json!({ "stored": true }),
                1,
            ))
        }
    }
}

/// One `fields` payload for `catalog.folder.edit`, in Python's statement order.
///
/// `edit_folder_movies` iterates `("title", "release_date", "duration")` and takes the
/// value only when it is **truthy** (`scanner.py:1748-1751`), so the column order is
/// fixed by the function, not by the request body's key order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FolderEditFields {
    /// `title`.
    pub title: Option<Json>,
    /// `release_date`.
    pub release_date: Option<Json>,
    /// `duration`.
    pub duration: Option<Json>,
}

impl FolderEditFields {
    /// Parses the command's `fields` object, applying Python's truthiness rule.
    ///
    /// # Errors
    ///
    /// [`ErrorCode::InvalidArguments`] when `fields` is not an object.
    pub fn parse(fields: &Json) -> Result<Self, StoragedError> {
        let object = fields.as_object().ok_or_else(|| {
            StoragedError::new(
                ErrorCode::InvalidArguments,
                "catalog.folder.edit: `fields` must be an object",
            )
        })?;
        let take = |name: &str| {
            object
                .get(name)
                .filter(|value| !python_falsy(value))
                .cloned()
        };
        Ok(Self {
            title: take("title"),
            release_date: take("release_date"),
            duration: take("duration"),
        })
    }

    /// The `(column, value)` pairs, in Python's order.
    #[must_use]
    pub fn pairs(&self) -> Vec<(&'static str, &Json)> {
        let mut pairs = Vec::new();
        for (name, value) in [
            ("title", &self.title),
            ("release_date", &self.release_date),
            ("duration", &self.duration),
        ] {
            if let Some(value) = value {
                pairs.push((name, value));
            }
        }
        pairs
    }

    /// Whether any column would be written (Python's `if not sets` → `400`).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pairs().is_empty()
    }
}

/// `PUT /api/folder/edit` (`scanner.py:1743-1758`), with **DIFF-030**.
///
/// Python's statement is
///
/// ```text
/// UPDATE movies SET <fields>, updated_at=datetime('now')
///  WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?
/// ```
///
/// with the descendant pattern built **unescaped** (`f"{folder_levels}/%"`, no
/// `ESCAPE`) — unlike `set_folder_tag`. `include_specials == false` appends
/// [`MAIN_ONLY`], which is DIFF-030: without it, editing `Show` renames the specials
/// under `Show/sp` and `Show/S01/Extras`.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] for an empty folder / no fields, or
/// [`ErrorCode::Sqlite`].
pub fn folder_edit(
    transaction: &Transaction<'_>,
    folder_levels: &str,
    media_root: &str,
    fields: &FolderEditFields,
    include_specials: bool,
) -> Result<CatalogOutcome, StoragedError> {
    if folder_levels.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.folder.edit: `folder_levels` is required",
        ));
    }
    let pairs = fields.pairs();
    if pairs.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.folder.edit: no fields to update",
        ));
    }
    // The column names are the three literals above, never request data, so building
    // the SET list is not an injection surface.
    let assignments: Vec<String> = pairs.iter().map(|(name, _)| format!("{name}=?")).collect();
    let sql = format!(
        "UPDATE movies SET {}, updated_at=datetime('now') \
         WHERE (folder_levels=? OR folder_levels LIKE ?) AND media_root=?{}",
        assignments.join(", "),
        specials_clause(include_specials),
    );
    let mut params: Vec<SqlValue> = pairs
        .iter()
        .map(|(_, value)| sql_value(value))
        .collect::<Vec<_>>();
    params.push(SqlValue::Text(folder_levels.to_owned()));
    // `f"{folder_levels}/%"`, unescaped: see the module docs.
    params.push(SqlValue::Text(format!("{folder_levels}/%")));
    params.push(SqlValue::Text(media_root.to_owned()));
    let updated = transaction
        .execute(&sql, rusqlite::params_from_iter(params))
        .map_err(sqlite_error)? as u64;
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "updated": updated }),
        updated,
    ))
}

/// `POST /api/folder/delete` (`scanner.py:1761-1773`) — **the one fenced catalog
/// command** (`03 §4.2`).
///
/// Three statements in Python's order: select the matching ids, delete their `tags`
/// rows one by one, then delete the `movies` rows with the same predicate. The count is
/// the number of ids selected, not the number of rows each statement removed, so a
/// concurrent change cannot make the response disagree with what was matched.
///
/// `include_specials == true` (the module's value, and this command's default) is
/// DIFF-030's documented exception: the user asked to delete the whole directory, so
/// `Show/sp` goes with it. `user_data` is **not** touched — see the module docs.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] for an empty folder or media root, or
/// [`ErrorCode::Sqlite`].
pub fn folder_delete(
    transaction: &Transaction<'_>,
    folder_levels: &str,
    media_root: &str,
    include_specials: bool,
) -> Result<CatalogOutcome, StoragedError> {
    if folder_levels.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.folder.delete: `folder_levels` is required",
        ));
    }
    if media_root.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.folder.delete: `media_root` is required",
        ));
    }
    let predicate = format!(
        "(folder_levels=? OR folder_levels LIKE ?) AND media_root=?{}",
        specials_clause(include_specials),
    );
    let descendant = format!("{folder_levels}/%");
    let ids: Vec<i64> = {
        let mut statement = transaction
            .prepare(&format!("SELECT id FROM movies WHERE {predicate}"))
            .map_err(sqlite_error)?;
        let rows = statement
            .query_map(
                rusqlite::params![folder_levels, descendant, media_root],
                |row| row.get::<_, i64>(0),
            )
            .map_err(sqlite_error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(sqlite_error)?
    };
    let count = ids.len() as u64;
    {
        let mut delete_tag = transaction
            .prepare("DELETE FROM tags WHERE movie_id=?")
            .map_err(sqlite_error)?;
        for id in &ids {
            delete_tag.execute([id]).map_err(sqlite_error)?;
        }
    }
    transaction
        .execute(
            &format!("DELETE FROM movies WHERE {predicate}"),
            rusqlite::params![folder_levels, descendant, media_root],
        )
        .map_err(sqlite_error)?;
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "deleted": count }),
        count,
    ))
}

/// `POST /api/folder/watched` (`database.py:1176-1213`).
///
/// `set_folder_tag` has four statement variants: add versus remove, and with or without
/// a `media_root` predicate. All four escape the folder name and use `ESCAPE '\'`, and
/// all four already carry the specials filter in Python — so for this command
/// `include_specials == false` is **fidelity**, not a fix.
///
/// `add` is `INSERT OR IGNORE … SELECT`, so replaying it twice inserts nothing the
/// second time (the `(movie_id, tag)` uniqueness constraint does the work).
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] for an empty folder or tag, or [`ErrorCode::Sqlite`].
pub fn folder_set_watched(
    transaction: &Transaction<'_>,
    folder_levels: &str,
    media_root: &str,
    tag: &str,
    add: bool,
    include_specials: bool,
) -> Result<CatalogOutcome, StoragedError> {
    if folder_levels.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.folder.set_watched: `folder_levels` is required",
        ));
    }
    if tag.is_empty() {
        // Unreachable through the route (`main.py:600` passes the literal "watched");
        // refused here because an empty tag would create a row nothing can remove.
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.folder.set_watched: `tag` is required",
        ));
    }
    // `set_folder_tag` always escapes and uses `ESCAPE '\'` (`database.py:1181-1212`),
    // unlike the two `scanner.py` statements — a folder called `100%_real` must not
    // match its siblings, and the B6 golden has exactly that pair (`Pct`).
    let descendant = mt_store::sql::folder_descendant_like(folder_levels);
    let scope = if media_root.is_empty() {
        ""
    } else {
        " AND media_root = ?"
    };
    let filter = specials_clause(include_specials);
    let matched = format!("(folder_levels = ? OR folder_levels LIKE ? ESCAPE '\\'){scope}{filter}");
    let affected = if add {
        let sql = format!(
            "INSERT OR IGNORE INTO tags (movie_id, tag, created_at) \
             SELECT id, ?, datetime('now') FROM movies WHERE {matched}"
        );
        let mut params = vec![SqlValue::Text(tag.to_owned())];
        params.push(SqlValue::Text(folder_levels.to_owned()));
        params.push(SqlValue::Text(descendant));
        if !media_root.is_empty() {
            params.push(SqlValue::Text(media_root.to_owned()));
        }
        transaction
            .execute(&sql, rusqlite::params_from_iter(params))
            .map_err(sqlite_error)? as u64
    } else {
        let sql = format!(
            "DELETE FROM tags WHERE tag = ? AND movie_id IN \
             (SELECT id FROM movies WHERE {matched})"
        );
        let mut params = vec![SqlValue::Text(tag.to_owned())];
        params.push(SqlValue::Text(folder_levels.to_owned()));
        params.push(SqlValue::Text(descendant));
        if !media_root.is_empty() {
            params.push(SqlValue::Text(media_root.to_owned()));
        }
        transaction
            .execute(&sql, rusqlite::params_from_iter(params))
            .map_err(sqlite_error)? as u64
    };
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "updated": affected }),
        affected,
    ))
}

/// `POST /api/folder/specials` (`database.py:1009-1020`).
///
/// `INSERT … ON CONFLICT(media_root, folder_levels) DO UPDATE` of the visibility flag,
/// with `updated_at=datetime('now')` refreshed on both branches. The route answers the
/// GET body afterwards, which the module re-reads through its own connection.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] for an empty root or folder, or [`ErrorCode::Sqlite`].
pub fn folder_specials_set(
    transaction: &Transaction<'_>,
    media_root: &str,
    folder_levels: &str,
    show_specials: bool,
) -> Result<CatalogOutcome, StoragedError> {
    if media_root.is_empty() || folder_levels.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.folder_specials.set: `media_root` and `folder_levels` are required",
        ));
    }
    transaction
        .execute(
            "INSERT INTO folder_special_settings (media_root, folder_levels, show_specials, updated_at) \
             VALUES (?,?,?,datetime('now')) \
             ON CONFLICT(media_root, folder_levels) DO UPDATE SET \
               show_specials=excluded.show_specials, \
               updated_at=datetime('now')",
            rusqlite::params![media_root, folder_levels, i64::from(show_specials)],
        )
        .map_err(sqlite_error)?;
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "show_specials": show_specials }),
        1,
    ))
}

/// `PUT /api/movies/{movie_id}` (`main.py:741-762`).
///
/// Five writable columns in Python's order, selected by **presence** (`if f in data`),
/// so `{"title": null}` writes SQL `NULL` — unlike `folder_edit`, which uses
/// truthiness. `updated_at=datetime('now')` is always appended.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] when no field is present, or [`ErrorCode::Sqlite`].
pub fn movie_edit(
    transaction: &Transaction<'_>,
    movie_id: i64,
    fields: &serde_json::Map<String, Json>,
) -> Result<CatalogOutcome, StoragedError> {
    const COLUMNS: [&str; 5] = ["title", "code", "actress", "release_date", "duration"];
    let mut assignments = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();
    for column in COLUMNS {
        if let Some(value) = fields.get(column) {
            assignments.push(format!("{column}=?"));
            params.push(sql_value(value));
        }
    }
    if assignments.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.movie.edit: no fields to update",
        ));
    }
    params.push(SqlValue::Integer(movie_id));
    let sql = format!(
        "UPDATE movies SET {}, updated_at=datetime('now') WHERE id=?",
        assignments.join(", "),
    );
    let updated = transaction
        .execute(&sql, rusqlite::params_from_iter(params))
        .map_err(sqlite_error)? as u64;
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "updated": updated }),
        updated,
    ))
}

/// `DELETE /api/movies/{movie_id}` (`database.py:1216-1219`).
///
/// `DELETE FROM movies WHERE id=?` and nothing else. `tags` disappears through the
/// `ON DELETE CASCADE` foreign key (`migrations.py:159`, `foreign_keys=ON` at
/// `database.py:79`), and `user_data` is left orphaned — see the module docs for why
/// that is reproduced rather than fixed.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn movie_delete(
    transaction: &Transaction<'_>,
    movie_id: i64,
) -> Result<CatalogOutcome, StoragedError> {
    let deleted = transaction
        .execute("DELETE FROM movies WHERE id=?", [movie_id])
        .map_err(sqlite_error)? as u64;
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "deleted": deleted }),
        deleted,
    ))
}

/// `POST /api/categories` and `PUT /api/categories/{id}` (`database.py:1141-1153`).
///
/// `movie_ids` is serialised with `json.dumps`, whose separators are `", "` and `": "`,
/// so [`py_json_dumps`] is the writer — `05-data-compat.md` §1 makes the JSON TEXT
/// columns byte-compatible, and the B6 golden stores `[1, 2, 13]` with the space.
///
/// Python's branch test is `if data.get("id")` — **truthiness**, so `id = 0` inserts.
/// The update path returns the id it was given; the insert path returns `lastrowid`.
///
/// # Errors
///
/// [`ErrorCode::InvalidArguments`] for an empty `name`, or [`ErrorCode::Sqlite`].
pub fn categories_save(
    transaction: &Transaction<'_>,
    id: Option<i64>,
    name: &str,
    movie_ids: &Json,
) -> Result<CatalogOutcome, StoragedError> {
    if name.is_empty() {
        return Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            "catalog.categories: `name` is required",
        ));
    }
    let serialized = py_json_dumps(&to_pyjson(movie_ids));
    match id.filter(|value| *value != 0) {
        Some(id) => {
            let updated = transaction
                .execute(
                    "UPDATE categories SET name=?, movie_ids=? WHERE id=?",
                    rusqlite::params![name, serialized, id],
                )
                .map_err(sqlite_error)? as u64;
            Ok(CatalogOutcome::counted(
                serde_json::json!({ "id": id, "updated": updated }),
                updated,
            ))
        }
        None => {
            transaction
                .execute(
                    "INSERT INTO categories (name, movie_ids) VALUES (?,?)",
                    rusqlite::params![name, serialized],
                )
                .map_err(sqlite_error)?;
            let id = transaction.last_insert_rowid();
            Ok(CatalogOutcome::counted(serde_json::json!({ "id": id }), 1))
        }
    }
}

/// `DELETE /api/categories/{id}` (`database.py:1155-1158`).
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn categories_delete(
    transaction: &Transaction<'_>,
    id: i64,
) -> Result<CatalogOutcome, StoragedError> {
    let deleted = transaction
        .execute("DELETE FROM categories WHERE id=?", [id])
        .map_err(sqlite_error)? as u64;
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "deleted": deleted }),
        deleted,
    ))
}

/// `POST /api/review-queue/{movie_id}/approve` (`database.py:1503-1510`), DIFF-019.
///
/// Python's `UPDATE … WHERE id=?` cannot reach a special by accident, so the filter is
/// a no-op for a main row and a **refusal** for a special id — which is the approved
/// policy: the queue never shows specials (DIFF-019), so approving one is not a
/// meaningful request.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn review_approve(
    transaction: &Transaction<'_>,
    movie_id: i64,
    include_specials: bool,
) -> Result<CatalogOutcome, StoragedError> {
    let sql = format!(
        "UPDATE movies SET pending_review=0, review_candidates=NULL WHERE id=?{}",
        specials_clause(include_specials),
    );
    let updated = transaction
        .execute(&sql, [movie_id])
        .map_err(sqlite_error)? as u64;
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "updated": updated }),
        updated,
    ))
}

/// `POST /api/review-queue/clear` (`database.py:1513-1517`), **DIFF-019**.
///
/// Python's statement has no `WHERE` at all, so it clears specials too and they leave
/// the queue permanently. DIFF-019 approves skipping them; with
/// `include_specials == false` the specials keep `pending_review=1`, which is what
/// `tests/catalog_commands.rs` asserts end to end.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn review_clear(
    transaction: &Transaction<'_>,
    include_specials: bool,
) -> Result<CatalogOutcome, StoragedError> {
    let sql = format!(
        "UPDATE movies SET pending_review=0, review_candidates=NULL{}",
        match include_specials {
            true => String::new(),
            // `WHERE COALESCE(...) != 'special'`, not ` AND ...`: the fragment in
            // `MAIN_ONLY` is an `AND` for statements that already have a `WHERE`.
            false => " WHERE COALESCE(content_role, 'main') != 'special'".to_owned(),
        },
    );
    let updated = transaction.execute(&sql, []).map_err(sqlite_error)? as u64;
    Ok(CatalogOutcome::counted(
        serde_json::json!({ "updated": updated }),
        updated,
    ))
}

/// The DIFF-019 / DIFF-030 `AND` fragment, or nothing when specials are included.
fn specials_clause(include_specials: bool) -> &'static str {
    if include_specials {
        ""
    } else {
        MAIN_ONLY
    }
}

/// Reads `scraper_plugins` and builds `_valid_scraper`'s runtime inputs.
///
/// `database.py:99-106` resolves a stored scraper name against four facts:
/// `enable_builtin_scraper_plugins` (env-only, `config.py:24`), the built-in name list,
/// the built-in control rows, and the enabled uploaded plugins. Three of the four live
/// in `scraper_plugins`, which storaged — the only writer — can read directly, so a
/// built-in the operator disabled in the plugin manager is **not** silently re-enabled
/// by a settings save.
///
/// The one fact this cannot see is `enable_builtin_scraper_plugins`, which is
/// environment-only and never enters the database. It is assumed `true` (the
/// `config.py:55` default); a deployment that turns every built-in off would normalise
/// to `"auto"` here where Python normalises to the configured plugin, and the read path
/// (`get_library_settings`) makes the same assumption, so the two agree with each other.
///
/// # Errors
///
/// [`ErrorCode::Sqlite`].
pub fn scraper_availability(
    transaction: &Transaction<'_>,
) -> Result<ScraperAvailability, StoragedError> {
    let mut availability = ScraperAvailability::default();
    let mut statement = transaction
        .prepare(
            "SELECT name, enabled, builtin, COALESCE(deleted, 0) FROM scraper_plugins ORDER BY name",
        )
        .map_err(sqlite_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(sqlite_error)?;
    let mut disabled = Vec::new();
    let mut enabled_plugins = Vec::new();
    for row in rows {
        let (name, enabled, builtin, deleted) = row.map_err(sqlite_error)?;
        let live = enabled == 1 && deleted == 0;
        if builtin == 1 {
            // `is_builtin_scraper_available_sync`: a control row makes a built-in
            // available only when it is enabled and not deleted.
            if !live {
                disabled.push(name);
            }
        } else if live {
            enabled_plugins.push(name);
        }
    }
    availability.disabled_builtins = disabled;
    availability.enabled_plugins = enabled_plugins;
    availability.default_scraper = default_scraper(&availability);
    Ok(availability)
}

/// `default_scraper_name_sync()` (`scraper_plugins.py:126-141`).
///
/// `"auto"` first, then the fixed preference list, then the first enabled uploaded
/// plugin in name order, then `"none"`. This is the last resort of `_valid_scraper`,
/// so it decides what an unknown stored name becomes.
fn default_scraper(availability: &ScraperAvailability) -> String {
    const PREFERRED: [&str; 6] = [
        "tmdb_movie",
        "tmdb_tv",
        "tmdb_collection",
        "bangumi",
        "javdatabase",
        "none",
    ];
    let available = |name: &str| {
        availability.builtin_enabled
            && availability.builtin_names.iter().any(|known| known == name)
            && !availability
                .disabled_builtins
                .iter()
                .any(|blocked| blocked == name)
    };
    if available("auto") {
        return "auto".to_owned();
    }
    for name in PREFERRED {
        if available(name) {
            return name.to_owned();
        }
    }
    if let Some(plugin) = availability.enabled_plugins.first() {
        return plugin.clone();
    }
    "none".to_owned()
}

/// Python truthiness for a JSON value.
fn python_falsy(value: &Json) -> bool {
    match value {
        Json::Null => true,
        Json::Bool(flag) => !flag,
        Json::Number(number) => number.as_f64().is_none_or(|value| value == 0.0),
        Json::String(text) => text.is_empty(),
        Json::Array(items) => items.is_empty(),
        Json::Object(pairs) => pairs.is_empty(),
    }
}

/// `item.get(key, "")` where the column is TEXT.
fn optional_text(value: Option<&Json>, key: &str) -> Result<String, StoragedError> {
    match value {
        None | Some(Json::Null) => Ok(String::new()),
        Some(Json::String(text)) => Ok(text.clone()),
        Some(other) => Err(StoragedError::new(
            ErrorCode::InvalidArguments,
            format!("`{key}` must be a string, got {other}"),
        )),
    }
}

/// Converts a request value into the SQLite storage class Python would bind.
///
/// `int` stays `INTEGER`, `float` stays `REAL` (so `95.0` and `95` differ, exactly as
/// in Python), `null` is SQL `NULL`, and `bool` is `0`/`1` — SQLite has no boolean
/// storage class and Python's `sqlite3` binds `True` as `1`.
fn sql_value(value: &Json) -> SqlValue {
    match value {
        Json::Null => SqlValue::Null,
        Json::Bool(flag) => SqlValue::Integer(i64::from(*flag)),
        Json::Number(number) => match number.as_i64() {
            Some(integer) => SqlValue::Integer(integer),
            None => SqlValue::Real(number.as_f64().unwrap_or(f64::NAN)),
        },
        Json::String(text) => SqlValue::Text(text.clone()),
        // A JSON array/object in a TEXT column would be stringified by Python's
        // `sqlite3` only for `bytes`/`str`; anything else raises. Reproducing the
        // raise is not useful for a route that never sends one, so the value is
        // serialised the way `json.dumps` would have.
        other => SqlValue::Text(py_json_dumps(&to_pyjson(other))),
    }
}

/// Converts a `serde_json` document into `mt-store`'s Python-shaped tree.
///
/// Needed because `movie_ids` must be written by [`py_json_dumps`] (Python's
/// separators), not by `serde_json`'s compact writer.
fn to_pyjson(value: &Json) -> PyValue {
    match value {
        Json::Null => PyValue::Null,
        Json::Bool(flag) => PyValue::Bool(*flag),
        Json::Number(number) => match number.as_i64() {
            Some(integer) => PyValue::Int(integer),
            None => PyValue::Float(number.as_f64().unwrap_or(f64::NAN)),
        },
        Json::String(text) => PyValue::String(text.clone()),
        Json::Array(items) => PyValue::Array(items.iter().map(to_pyjson).collect()),
        Json::Object(pairs) => PyValue::Object(
            pairs
                .iter()
                .map(|(key, value)| (key.clone(), to_pyjson(value)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_truthiness_matches_the_falsy_constants() {
        for falsy in [
            serde_json::json!(null),
            serde_json::json!(false),
            serde_json::json!(0),
            serde_json::json!(0.0),
            serde_json::json!(""),
            serde_json::json!([]),
            serde_json::json!({}),
        ] {
            assert!(python_falsy(&falsy), "{falsy} must be falsy");
        }
        for truthy in [
            serde_json::json!(true),
            serde_json::json!(1),
            serde_json::json!("x"),
            serde_json::json!([0]),
            serde_json::json!({"a": 0}),
        ] {
            assert!(!python_falsy(&truthy), "{truthy} must be truthy");
        }
    }

    #[test]
    fn folder_edit_fields_drop_python_falsy_values() {
        let fields = FolderEditFields::parse(
            &serde_json::json!({"title": "", "release_date": "2020-01-01", "duration": 0}),
        )
        .expect("parse");
        assert_eq!(fields.pairs().len(), 1);
        assert_eq!(fields.pairs()[0].0, "release_date");
    }

    #[test]
    fn movie_ids_are_serialised_with_python_separators() {
        // `json.dumps([1, 2, 13])` is `"[1, 2, 13]"` — the space after the comma is
        // part of `05-data-compat.md` §1's byte-exact JSON TEXT rule.
        assert_eq!(
            py_json_dumps(&to_pyjson(&serde_json::json!([1, 2, 13]))),
            "[1, 2, 13]"
        );
        assert_eq!(py_json_dumps(&to_pyjson(&serde_json::json!([]))), "[]");
    }

    #[test]
    fn the_specials_clause_is_the_registry_predicate() {
        assert_eq!(
            specials_clause(false),
            " AND COALESCE(content_role, 'main') != 'special'"
        );
        assert_eq!(specials_clause(true), "");
    }

    #[test]
    fn an_integer_and_a_real_keep_their_storage_class() {
        assert_eq!(sql_value(&serde_json::json!(95)), SqlValue::Integer(95));
        assert_eq!(sql_value(&serde_json::json!(95.0)), SqlValue::Real(95.0));
        assert_eq!(sql_value(&serde_json::json!(true)), SqlValue::Integer(1));
        assert_eq!(sql_value(&serde_json::json!(null)), SqlValue::Null);
    }
}
